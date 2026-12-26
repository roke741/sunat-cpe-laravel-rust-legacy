//! Assemble a beta request in memory. This route has no transport or database handle.
use std::sync::Arc;

use invoicing_core::InvoiceRequest;
use invoicing_provider::{PackagedDocument, beta};
use jiff::{Timestamp, ToSpan, civil::Date, tz::TimeZone};
use laravel::axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use serde_json::{Value, json};

use crate::{Failure, identity::BetaIdentity};

// Diagnostic only. Preparing an old fixture does not reserve or submit it.
fn within_window(issued: Date, now: Timestamp) -> Result<bool, jiff::Error> {
    let today = TimeZone::get("America/Lima")?.to_datetime(now).date();
    Ok((today.checked_sub(3.days())?..=today).contains(&issued))
}

pub(super) fn routes(route: &mut laravel::routing::Router, identity: Arc<BetaIdentity>) {
    route.post("/v1/beta/preflight", move |body| async move {
        crate::http_response(check(State(identity), body).await)
    });
}

async fn check(
    State(identity): State<Arc<BetaIdentity>>,
    body: Result<Json<InvoiceRequest>, JsonRejection>,
) -> Result<Json<Value>, Failure> {
    let Json(input) = body.map_err(|e| Failure(e.status(), json!({"error":"invalid_request"})))?;
    let invoice = input.validate()?;
    if invoice.issuer_ruc() != identity.ruc() {
        return Err(Failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error":"issuer_mismatch"}),
        ));
    }
    let failed = || {
        Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error":"preflight_failed"}),
        )
    };
    let issued = invoice.issue_date();
    let in_window = within_window(issued, Timestamp::now()).map_err(|_| failed())?;
    tokio::task::spawn_blocking(move || {
        let package =
            invoicing_ubl::build(&invoice, identity.certificate()).map_err(|_| failed())?;
        let document = PackagedDocument {
            document_id: invoice.document_id(),
            file_name: format!("{}.zip", package.stem),
            bytes: package.zip,
        };
        let request = beta::prepare(
            identity.ruc(),
            identity.username(),
            identity.password(),
            &document,
        )
        .map_err(|_| failed())?;
        // Discard the WS-Security envelope. It contains the password.
        Ok(Json(json!({
            "mode":"beta_preflight", "status":"prepared", "sent":false,
            "document_id":document.document_id, "currency":"PEN", "total":invoice.total(),
            "within_submission_window":in_window,
            "standard_rate_year_reviewed":(2026..=2029).contains(&issued.year()),
            "zip_bytes":document.bytes.len(), "operation":"sendBill", "endpoint":request.endpoint()
        })))
    })
    .await
    .map_err(|_| failed())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submission_window_uses_lima_midnight_across_new_year() {
        let issued = "2026-12-30".parse().unwrap();
        for (instant, expected) in [
            ("2026-12-30T04:59:59Z", false),
            ("2026-12-30T05:00:00Z", true),
            ("2027-01-03T04:59:59Z", true),
            ("2027-01-03T05:00:00Z", false),
        ] {
            assert_eq!(
                within_window(issued, instant.parse().unwrap()).unwrap(),
                expected
            );
        }
    }
}
