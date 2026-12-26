use std::sync::Arc;

use invoicing_core::Sale;
use invoicing_storage::Artifact;
use laravel::axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{App, Failure};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DraftRequest {
    type_code: String,
    series: String,
    number: i32,
    rate_percent: u32,
    sale: Sale,
}

impl DraftRequest {
    // These constraints define the local experiment, not fiscal validation.
    fn validate_key(&self) -> Result<(), Failure> {
        let prefix = match self.type_code.as_str() {
            "01" => 'F',
            "03" => 'B',
            _ => return Err(invalid("type_code", "expected 01 or 03")),
        };
        if self.series.len() != 4
            || !self.series.starts_with(prefix)
            || !self
                .series
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return Err(invalid(
                "series",
                "expected F or B and three uppercase letters or digits matching the type",
            ));
        }
        if !(1..=99_999_999).contains(&self.number) {
            return Err(invalid("number", "expected 1 to 99999999"));
        }
        Ok(())
    }
}

#[derive(sqlx::FromRow, Serialize)]
struct Draft {
    id: Uuid,
    issuer: String,
    request: Value,
    totals: Value,
}

fn invalid(path: &str, message: &str) -> Failure {
    Failure(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({"error":"invalid_field","path":path,"message":message}),
    )
}

async fn find(db: &PgPool, key: &DraftRequest) -> Result<Option<Draft>, Failure> {
    Ok(sqlx::query_as("SELECT id, issuer, request, totals FROM drafts WHERE type_code=$1 AND series=$2 AND number=$3")
        .bind(&key.type_code).bind(&key.series).bind(key.number)
        .fetch_optional(db).await?)
}

pub(super) async fn create(
    State(app): State<Arc<App>>,
    body: Result<Json<DraftRequest>, JsonRejection>,
) -> Result<impl IntoResponse, Failure> {
    let Json(input) =
        body.map_err(|err| Failure(err.status(), json!({"error":"invalid_request"})))?;
    input.validate_key()?;
    let request = json!(input);
    // Read first so a replay uses the original calculation even if rules change.
    let (status, draft) = if let Some(existing) = find(&app.db, &input).await? {
        (StatusCode::OK, existing)
    } else {
        let totals = input.sale.calculate(input.rate_percent).map_err(|e| {
            if e.path == "rate_percent" {
                invalid(&e.path, &e.message)
            } else {
                invalid(&format!("sale.{}", e.path), &e.message)
            }
        })?;
        let inserted = sqlx::query_as::<_, Draft>(
            "INSERT INTO drafts (id, issuer, type_code, series, number, request, totals)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (type_code, series, number) DO NOTHING
             RETURNING id, issuer, request, totals",
        )
        .bind(Uuid::new_v4())
        .bind(&app.config.issuer)
        .bind(&input.type_code)
        .bind(&input.series)
        .bind(input.number)
        .bind(&request)
        .bind(json!(totals))
        .fetch_optional(&app.db)
        .await?;
        match inserted {
            Some(row) => (StatusCode::CREATED, row),
            // A concurrent transaction won. Read its committed result in a new statement.
            None => (
                StatusCode::OK,
                find(&app.db, &input)
                    .await?
                    .ok_or(sqlx::Error::RowNotFound)?,
            ),
        }
    };
    if draft.request != request {
        return Err(Failure(
            StatusCode::CONFLICT,
            json!({"error":"number_in_use"}),
        ));
    }
    // The database is authoritative. Repeating POST also repairs a missing snapshot.
    let store = app.store.clone();
    let id = draft.id;
    let response = json!(draft);
    let bytes = response.to_string().into_bytes();
    let stored =
        tokio::task::spawn_blocking(move || store.put(id, Artifact::DraftJson, &bytes)).await;
    if !matches!(stored, Ok(Ok(()))) {
        return Err(Failure(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"snapshot_unavailable","id":id}),
        ));
    }
    Ok((status, Json(response)))
}

pub(super) async fn get(
    State(app): State<Arc<App>>,
    Path(id): Path<Uuid>,
) -> Result<impl IntoResponse, Failure> {
    let draft =
        sqlx::query_as::<_, Draft>("SELECT id, issuer, request, totals FROM drafts WHERE id=$1")
            .bind(id)
            .fetch_optional(&app.db)
            .await?
            .ok_or_else(|| Failure(StatusCode::NOT_FOUND, json!({"error":"draft_not_found"})))?;
    Ok(Json(draft))
}
