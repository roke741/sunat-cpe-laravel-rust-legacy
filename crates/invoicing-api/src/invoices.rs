use invoicing_core::{InvoiceRequest, ValidationError};
use invoicing_provider::{InvoicingProvider, LookupRequest, PackagedDocument};
use invoicing_storage::Artifact;
use laravel::axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

use crate::{
    App, Failure,
    records::{self, Record},
    simulator::Simulation,
};

struct Service {
    app: Arc<App>,
    simulation: Simulation,
}

pub(super) fn routes(route: &mut laravel::routing::Router, app: Arc<App>, simulation: Simulation) {
    let service = Arc::new(Service { app, simulation });
    let state = service.clone();
    route.post("/v1/invoices", move |body| async move {
        crate::http_response(create(State(state), body).await)
    });
    let state = service.clone();
    route.get("/v1/invoices/{id}", move |path| async move {
        crate::http_response(show(State(state), path).await)
    });
    let state = service.clone();
    route.post("/v1/invoices/{id}/reconcile", move |path| async move {
        crate::http_response(reconcile(State(state), path).await)
    });
    let state = service.clone();
    route.post("/v1/invoices/{id}/retry", move |path| async move {
        crate::http_response(retry(State(state), path).await)
    });
    route.get("/v1/invoices/{id}/{file}", move |path| async move {
        crate::http_response(download(State(service), path).await)
    });
}

impl From<ValidationError> for Failure {
    fn from(e: ValidationError) -> Self {
        Self(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error":"invalid_field","path":e.path,"message":e.message}),
        )
    }
}
type Result<T> = std::result::Result<T, Failure>;

fn summary(record: &Record, created: bool) -> Response {
    let code = match record.status.as_str() {
        "ready" | "submitting" | "unknown" | "pending" => StatusCode::ACCEPTED,
        _ if created => StatusCode::CREATED,
        _ => StatusCode::OK,
    };
    (
        code,
        Json(json!({
            "simulation":true,"id":record.id,"document_id":record.document_id,
            "total":record.total,"currency":"PEN","status":record.status,
            "attempt":record.attempt,"ticket":record.ticket,"detail":record.detail,
            "cdr_available":record.cdr.is_some()
        })),
    )
        .into_response()
}

impl Service {
    async fn load(&self, id: Uuid) -> Result<Record> {
        records::get(&self.app.db, id)
            .await?
            .ok_or_else(|| Failure(StatusCode::NOT_FOUND, json!({"error":"invoice_not_found"})))
    }

    /// PostgreSQL is authoritative. Replaying the same request also repairs missing local copies.
    async fn archive(&self, record: &Record) -> Result<()> {
        let store = self.app.store.clone();
        let (id, xml, zip, cdr) = (
            record.id,
            record.xml.clone(),
            record.zip.clone(),
            record.cdr.clone(),
        );
        let result = tokio::task::spawn_blocking(move || {
            store.put(id, Artifact::SignedXml, &xml)?;
            store.put(id, Artifact::SubmissionZip, &zip)?;
            if let Some(bytes) = cdr {
                store.put(id, Artifact::CdrZip, &bytes)?;
            }
            Ok::<_, std::io::Error>(())
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            return Err(Failure(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error":"archive_unavailable","id":id}),
            ));
        }
        Ok(())
    }

    /// Only the winning database update may start a transmission. Never hold a DB connection over HTTP.
    async fn submit(&self, record: Record) -> Result<Record> {
        self.archive(&record).await?;
        let db = &self.app.db;
        let Some(claimed) = records::claim(db, record.id, record.attempt).await? else {
            return self.load(record.id).await;
        };
        let doc = PackagedDocument {
            document_id: claimed.document_id.clone(),
            file_name: format!("{}.zip", claimed.stem),
            bytes: record.zip,
        };
        let outcome = self.simulation.client.submit(&doc).await;
        let saved = records::finish(db, &claimed, &outcome).await?;
        if saved.cdr.is_some() {
            self.archive(&saved).await?;
        }
        Ok(saved)
    }
}

async fn create(
    State(service): State<Arc<Service>>,
    body: std::result::Result<Json<InvoiceRequest>, JsonRejection>,
) -> Result<Response> {
    let Json(input) = body.map_err(|e| Failure(e.status(), json!({"error":"invalid_request"})))?;
    let request = json!(input);
    if request["issuer"] != service.simulation.issuer {
        return Err(Failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error":"simulation_issuer_required"}),
        ));
    }
    let key = input.document_id()?;
    let db = &service.app.db;
    let (record, created) = if let Some(saved) = records::find(db, &key).await? {
        (saved, false)
    } else {
        let invoice = input.validate()?;
        let total = invoice.total().to_owned();
        let certificate = service.simulation.certificate.clone();
        let package =
            tokio::task::spawn_blocking(move || invoicing_ubl::build(&invoice, &certificate))
                .await
                .ok()
                .and_then(|r| r.ok())
                .ok_or_else(|| {
                    Failure(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({"error":"invoice_build_failed"}),
                    )
                })?;
        records::insert(db, &key, &request, &total, &package).await?
    };
    if record.request != request {
        return Err(Failure(
            StatusCode::CONFLICT,
            json!({"error":"number_in_use"}),
        ));
    }
    if record.status == "ready" {
        Ok(summary(&service.submit(record).await?, created))
    } else {
        service.archive(&record).await?;
        Ok(summary(&record, created))
    }
}

async fn show(State(service): State<Arc<Service>>, Path(id): Path<Uuid>) -> Result<Response> {
    Ok(summary(&service.load(id).await?, false))
}

async fn retry(State(service): State<Arc<Service>>, Path(id): Path<Uuid>) -> Result<Response> {
    let record = service.load(id).await?;
    if !matches!(record.status.as_str(), "ready" | "not_processed") {
        return Err(Failure(
            StatusCode::CONFLICT,
            json!({"error":"retry_not_allowed","status":record.status}),
        ));
    }
    Ok(summary(&service.submit(record).await?, false))
}

async fn reconcile(State(service): State<Arc<Service>>, Path(id): Path<Uuid>) -> Result<Response> {
    let mut record = service.load(id).await?;
    if matches!(record.status.as_str(), "unknown" | "pending" | "submitting") {
        let request = LookupRequest {
            document_id: record.document_id.clone(),
            ticket: record.ticket.clone(),
        };
        // A lookup failure cannot prove the original submission did not arrive.
        let outcome = service.simulation.client.lookup(&request).await;
        record = match outcome {
            Ok(result) if result.is_final() => {
                records::finish(&service.app.db, &record, &result).await?
            }
            _ => service.load(id).await?,
        };
    }
    service.archive(&record).await?;
    Ok(summary(&record, false))
}

async fn download(
    State(service): State<Arc<Service>>,
    Path((id, file)): Path<(Uuid, String)>,
) -> Result<Response> {
    let record = service.load(id).await?;
    let (content_type, name, bytes) = match file.as_str() {
        "xml" => (
            "application/xml",
            format!("{}.xml", record.stem),
            record.xml,
        ),
        "zip" => (
            "application/zip",
            format!("{}.zip", record.stem),
            record.zip,
        ),
        "cdr" => (
            "application/zip",
            format!("R-{}.zip", record.stem),
            record.cdr.ok_or_else(|| {
                Failure(StatusCode::NOT_FOUND, json!({"error":"cdr_unavailable"}))
            })?,
        ),
        _ => {
            return Err(Failure(
                StatusCode::NOT_FOUND,
                json!({"error":"artifact_not_found"}),
            ));
        }
    };
    let disposition = format!("attachment; filename=\"{name}\"");
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, &disposition),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::HeaderName::from_static("x-invoicing-mode"),
                "simulation",
            ),
        ],
        bytes,
    )
        .into_response())
}
