//! Durable invoice records. PostgreSQL holds the exact bytes and the delivery state.
use invoicing_provider::{Outcome, ProviderMessage};
use invoicing_ubl::InvoicePackage;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const MAX_REASON_CHARS: usize = 500;

#[derive(Clone, sqlx::FromRow)]
pub(crate) struct Record {
    pub id: Uuid,
    pub document_id: String,
    pub request: Value,
    pub total: String,
    pub stem: String,
    pub xml: Vec<u8>,
    pub zip: Vec<u8>,
    pub cdr: Option<Vec<u8>>,
    pub status: String,
    pub attempt: i32,
    pub ticket: Option<String>,
    pub detail: Value,
}

pub(crate) async fn find(db: &PgPool, document_id: &str) -> sqlx::Result<Option<Record>> {
    sqlx::query_as("SELECT * FROM invoices WHERE document_id=$1")
        .bind(document_id)
        .fetch_optional(db)
        .await
}

pub(crate) async fn get(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Record>> {
    sqlx::query_as("SELECT * FROM invoices WHERE id=$1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Returns the stored record and whether this call inserted it. The caller must
/// compare `request` when it was already there.
pub(crate) async fn insert(
    db: &PgPool,
    document_id: &str,
    request: &Value,
    total: &str,
    package: &InvoicePackage,
) -> sqlx::Result<(Record, bool)> {
    let inserted = sqlx::query_as::<_, Record>(
        "INSERT INTO invoices (id, document_id, request, total, stem, xml, zip)
         VALUES ($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (document_id) DO NOTHING
         RETURNING *",
    )
    .bind(Uuid::new_v4())
    .bind(document_id)
    .bind(request)
    .bind(total)
    .bind(&package.stem)
    .bind(package.signed.xml.as_bytes())
    .bind(&package.zip)
    .fetch_optional(db)
    .await?;
    match inserted {
        Some(record) => Ok((record, true)),
        // A concurrent transaction won. Read its committed row in a new statement.
        None => Ok((
            find(db, document_id)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?,
            false,
        )),
    }
}

/// Starts the next attempt. Only the caller that receives a record may submit it.
pub(crate) async fn claim(
    db: &PgPool,
    id: Uuid,
    expected_attempt: i32,
) -> sqlx::Result<Option<Record>> {
    sqlx::query_as(
        "UPDATE invoices
         SET status='submitting', attempt=attempt+1, ticket=NULL, detail='{}'
         WHERE id=$1 AND attempt=$2 AND status IN ('ready', 'not_processed')
         RETURNING *",
    )
    .bind(id)
    .bind(expected_attempt)
    .fetch_optional(db)
    .await
}

/// Records an outcome if `record` is still the current state, and returns the
/// current row either way. A failed lookup has no outcome and must not be passed
/// here: `NotProcessed` enables resending, so it has to be conclusive.
pub(crate) async fn finish(
    db: &PgPool,
    record: &Record,
    outcome: &Outcome,
) -> sqlx::Result<Record> {
    if applies(&record.status, outcome) {
        let (status, cdr, ticket, detail) = columns(outcome);
        let updated = sqlx::query_as::<_, Record>(
            "UPDATE invoices
             SET status=$4, cdr=$5, ticket=COALESCE($6, ticket), detail=$7
             WHERE id=$1 AND attempt=$2 AND status=$3
             RETURNING *",
        )
        .bind(record.id)
        .bind(record.attempt)
        .bind(&record.status)
        .bind(status)
        .bind(cdr)
        .bind(ticket)
        .bind(detail)
        .fetch_optional(db)
        .await?;
        if let Some(updated) = updated {
            return Ok(updated);
        }
    }
    get(db, record.id).await?.ok_or(sqlx::Error::RowNotFound)
}

/// Mirrors `invoicing_provider::transition` for the stored status names.
fn applies(status: &str, outcome: &Outcome) -> bool {
    match status {
        "submitting" | "unknown" => true,
        // The stored ticket is stronger evidence than an unclear result or another ticket.
        "pending" => !matches!(
            outcome,
            Outcome::Pending { .. } | Outcome::UnknownDelivery { .. }
        ),
        _ => false,
    }
}

fn columns(outcome: &Outcome) -> (&'static str, Option<&[u8]>, Option<&str>, Value) {
    match outcome {
        Outcome::Accepted { observations, cdr } => (
            if observations.is_empty() {
                "accepted"
            } else {
                "accepted_with_observations"
            },
            Some(cdr),
            None,
            json!({"observations": messages(observations)}),
        ),
        Outcome::Rejected { reasons, cdr } => (
            "rejected",
            Some(cdr),
            None,
            json!({"reasons": messages(reasons)}),
        ),
        Outcome::Pending { ticket } => ("pending", None, Some(ticket), json!({})),
        Outcome::NotProcessed { reason } => (
            "not_processed",
            None,
            None,
            json!({"reason": safe_reason(reason)}),
        ),
        Outcome::UnknownDelivery { reason } => (
            "unknown",
            None,
            None,
            json!({"reason": safe_reason(reason)}),
        ),
    }
}

fn messages(items: &[ProviderMessage]) -> Vec<Value> {
    items
        .iter()
        .map(|item| json!({"code": item.code, "message": item.message}))
        .collect()
}

/// Bounds the text and drops control characters; jsonb cannot store NUL.
fn safe_reason(reason: &str) -> String {
    reason
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_REASON_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use invoicing_signing::SignedXml;

    fn package(marker: &str) -> InvoicePackage {
        InvoicePackage {
            stem: "20123456786-01-F001-1".into(),
            signed: SignedXml {
                xml: format!("<Invoice>{marker}</Invoice>"),
                digest_value: "digest".into(),
            },
            zip: marker.as_bytes().to_vec(),
        }
    }

    async fn ready(db: &PgPool) -> Record {
        insert(db, "F001-1", &json!({"n": 1}), "236.00", &package("a"))
            .await
            .unwrap()
            .0
    }

    async fn submitting(db: &PgPool) -> Record {
        let record = ready(db).await;
        claim(db, record.id, 0).await.unwrap().unwrap()
    }

    fn accepted(codes: &[&str]) -> Outcome {
        Outcome::Accepted {
            observations: codes
                .iter()
                .map(|code| ProviderMessage {
                    code: (*code).into(),
                    message: "note".into(),
                })
                .collect(),
            cdr: vec![1, 2, 3],
        }
    }

    fn rejected() -> Outcome {
        Outcome::Rejected {
            reasons: vec![ProviderMessage {
                code: "2017".into(),
                message: "bad".into(),
            }],
            cdr: vec![4],
        }
    }

    fn pending(ticket: &str) -> Outcome {
        Outcome::Pending {
            ticket: ticket.into(),
        }
    }

    fn not_processed() -> Outcome {
        Outcome::NotProcessed {
            reason: "refused".into(),
        }
    }

    fn unknown() -> Outcome {
        Outcome::UnknownDelivery {
            reason: "timeout".into(),
        }
    }

    #[test]
    fn only_open_states_take_outcomes() {
        for outcome in [
            accepted(&[]),
            rejected(),
            pending("t"),
            not_processed(),
            unknown(),
        ] {
            assert!(applies("submitting", &outcome));
            assert!(applies("unknown", &outcome));
            let conclusive = !matches!(
                outcome,
                Outcome::Pending { .. } | Outcome::UnknownDelivery { .. }
            );
            assert_eq!(applies("pending", &outcome), conclusive);
            for closed in [
                "ready",
                "not_processed",
                "accepted",
                "accepted_with_observations",
                "rejected",
            ] {
                assert!(!applies(closed, &outcome), "{closed}");
            }
        }
    }

    #[test]
    fn reasons_are_bounded_and_storable() {
        assert_eq!(safe_reason("a\0b\nc"), "a b c");
        assert_eq!(
            safe_reason(&"\u{f1}".repeat(600)).chars().count(),
            MAX_REASON_CHARS
        );
    }

    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "needs DATABASE_URL with permission to create disposable databases"]
    async fn concurrent_inserts_keep_one_package(db: PgPool) {
        let request = json!({"n": 1});
        let (first, second) = (package("a"), package("b"));
        let (a, b) = tokio::join!(
            insert(&db, "F001-1", &request, "236.00", &first),
            insert(&db, "F001-1", &request, "236.00", &second),
        );
        let ((a, a_inserted), (b, b_inserted)) = (a.unwrap(), b.unwrap());
        assert_ne!(a_inserted, b_inserted);
        assert_eq!((a.id, &a.xml, &a.zip), (b.id, &b.xml, &b.zip));
        let winner = if a_inserted { &first } else { &second };
        assert_eq!(a.xml, winner.signed.xml.as_bytes());
        assert_eq!(a.zip, winner.zip);
        assert_eq!((a.status.as_str(), a.attempt), ("ready", 0));
    }

    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "needs DATABASE_URL with permission to create disposable databases"]
    async fn concurrent_claims_have_one_winner(db: PgPool) {
        let id = ready(&db).await.id;
        let (a, b) = tokio::join!(claim(&db, id, 0), claim(&db, id, 0));
        let winners: Vec<_> = [a.unwrap(), b.unwrap()].into_iter().flatten().collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(
            (winners[0].status.as_str(), winners[0].attempt),
            ("submitting", 1)
        );
        assert!(claim(&db, id, 1).await.unwrap().is_none());
    }

    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "needs DATABASE_URL with permission to create disposable databases"]
    async fn stale_results_do_not_touch_a_newer_attempt(db: PgPool) {
        let first = submitting(&db).await;
        let released = finish(&db, &first, &not_processed()).await.unwrap();
        assert_eq!(released.status, "not_processed");
        assert_eq!(released.detail, json!({"reason": "refused"}));
        assert!(claim(&db, first.id, 0).await.unwrap().is_none());
        let second = claim(&db, first.id, 1).await.unwrap().unwrap();
        assert_eq!((second.attempt, &second.detail), (2, &json!({})));

        let current = finish(&db, &first, &unknown()).await.unwrap();
        assert_eq!(
            (current.status.as_str(), current.attempt),
            ("submitting", 2)
        );
    }

    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "needs DATABASE_URL with permission to create disposable databases"]
    async fn pending_keeps_its_ticket_until_a_final_decision(db: PgPool) {
        let started = submitting(&db).await;
        let uncertain = finish(&db, &started, &unknown()).await.unwrap();
        assert_eq!(uncertain.status, "unknown");
        assert!(claim(&db, started.id, 1).await.unwrap().is_none());

        let waiting = finish(&db, &uncertain, &pending("t1")).await.unwrap();
        for unclear in [unknown(), pending("t2")] {
            let same = finish(&db, &waiting, &unclear).await.unwrap();
            assert_eq!(
                (same.status.as_str(), same.ticket.as_deref()),
                ("pending", Some("t1"))
            );
        }
        assert!(claim(&db, started.id, 1).await.unwrap().is_none());

        let decided = finish(&db, &waiting, &accepted(&["4000"])).await.unwrap();
        assert_eq!(decided.status, "accepted_with_observations");
        assert_eq!(decided.cdr.as_deref(), Some(&[1, 2, 3][..]));
        assert_eq!(decided.ticket.as_deref(), Some("t1"));
        assert_eq!(
            decided.detail,
            json!({"observations": [{"code": "4000", "message": "note"}]})
        );

        // Neither the final snapshot nor older ones can replace the decision.
        for snapshot in [&started, &uncertain, &waiting, &decided] {
            let kept = finish(&db, snapshot, &rejected()).await.unwrap();
            assert_eq!(kept.status, "accepted_with_observations");
            assert_eq!(kept.cdr, decided.cdr);
        }
        assert!(claim(&db, started.id, 1).await.unwrap().is_none());
    }

    #[sqlx::test(migrations = "../../migrations")]
    #[ignore = "needs DATABASE_URL with permission to create disposable databases"]
    async fn rejection_is_stored_with_its_reasons(db: PgPool) {
        let started = submitting(&db).await;
        finish(&db, &started, &rejected()).await.unwrap();
        let stored = find(&db, "F001-1").await.unwrap().unwrap();
        assert_eq!(stored.status, "rejected");
        assert_eq!(stored.cdr.as_deref(), Some(&[4][..]));
        assert_eq!(
            stored.detail,
            json!({"reasons": [{"code": "2017", "message": "bad"}]})
        );
        assert_eq!((stored.xml, stored.zip), (started.xml, started.zip));
    }
}
