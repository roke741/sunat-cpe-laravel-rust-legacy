//! Real HTTP on two ephemeral loopback ports, with its own database per test.
mod support;
use invoicing_api::{Config, Scenario, router};
use invoicing_storage::LocalStore;
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    io::{Cursor, Read},
    path::Path,
    sync::Arc,
};
use support::{check_download, check_schema};
use tokio::{net::TcpListener, task::JoinHandle};

const TOKEN: &str = "local-simulation-test-token-only-0001";

fn sample() -> Value {
    serde_json::from_str(include_str!("../../../examples/invoice.json")).unwrap()
}

struct Server {
    task: JoinHandle<()>,
    url: String,
    client: Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(db: &PgPool, root: &Path, scenario: Option<Scenario>) -> Self {
        let mut config = Config::new("demo".into(), TOKEN.into()).unwrap();
        if let Some(scenario) = scenario {
            config = config.simulate(scenario);
        }
        let app = router(config, db.clone(), Arc::new(LocalStore::new(root).unwrap()))
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1/invoices", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { laravel::axum::serve(listener, app).await.unwrap() });
        Self {
            task,
            url,
            client: Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap(),
        }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.url))
            .bearer_auth(TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }

    async fn bytes(&self, path: &str, status: u16) -> Vec<u8> {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 && path.matches('/').count() == 2 {
            let headers = response.headers();
            assert_eq!(headers["cache-control"], "no-store");
            assert_eq!(headers["x-invoicing-mode"], "simulation");
            let file = path.rsplit('/').next().unwrap();
            let content_type = if file == "xml" {
                "application/xml"
            } else {
                "application/zip"
            };
            assert_eq!(headers["content-type"], content_type);
            assert!(
                headers["content-disposition"]
                    .to_str()
                    .unwrap()
                    .starts_with("attachment; filename=")
            );
        }
        response.bytes().await.unwrap().to_vec()
    }
}

async fn counts(db: &PgPool) -> (i32, i32) {
    sqlx::query_as("SELECT submissions,lookups FROM simulated_receipts WHERE document_id='F001-1'")
        .fetch_one(db)
        .await
        .unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_posts_deliver_once_and_return_exact_artifacts(db: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(&db, dir.path(), Some(Scenario::Accept)).await;
    let (a, b) = tokio::join!(server.post("", sample()), server.post("", sample()));
    assert!(
        matches!(a.0, 200..=202) && matches!(b.0, 200..=202),
        "{a:?} {b:?}"
    );
    assert_eq!(a.1["id"], b.1["id"]);
    let id = a.1["id"].as_str().unwrap();
    let saved: Value = serde_json::from_slice(&server.bytes(&format!("/{id}"), 200).await).unwrap();
    assert_eq!(saved["status"], "accepted", "{saved}");
    assert_eq!(saved["simulation"], true);
    assert_eq!(saved["total"], "236.00");
    assert_eq!(saved["attempt"], 1);
    let xml = server.bytes(&format!("/{id}/xml"), 200).await;
    let zip = server.bytes(&format!("/{id}/zip"), 200).await;
    let cdr = server.bytes(&format!("/{id}/cdr"), 200).await;
    check_download(&xml);
    check_schema(dir.path(), "Invoice", &xml);
    let mut archive = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
    let mut extracted = Vec::new();
    archive
        .by_name("20123456786-01-F001-1.xml")
        .unwrap()
        .read_to_end(&mut extracted)
        .unwrap();
    assert_eq!(extracted, xml);
    let receipt = invoicing_ubl::parse_cdr_zip(&cdr, "F001-1").unwrap();
    assert_eq!(receipt.response_code, "0");
    check_schema(dir.path(), "ApplicationResponse", receipt.xml.as_bytes());
    let stored: (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT i.xml, i.zip, i.cdr, s.cdr FROM invoices i JOIN simulated_receipts s USING(document_id) WHERE i.id=$1"
    ).bind(id.parse::<uuid::Uuid>().unwrap()).fetch_one(&db).await.unwrap();
    assert_eq!(stored.0, xml);
    assert_eq!(stored.1, zip);
    assert_eq!(stored.2, cdr);
    assert_eq!(stored.3, cdr);
    for (suffix, bytes) in [
        ("signed.xml", xml),
        ("submission.zip", zip),
        ("cdr.zip", cdr),
    ] {
        assert_eq!(
            std::fs::read(dir.path().join(format!("{id}.{suffix}"))).unwrap(),
            bytes
        );
    }
    let mut conflicting = sample();
    conflicting["lines"][0]["quantity"] = json!("3");
    assert_eq!(server.post("", conflicting).await.0, 409);
    assert_eq!(server.post("", sample()).await, (200, saved));
    assert_eq!(
        server.post(&format!("/{id}/retry"), Value::Null).await.0,
        409
    );
    assert_eq!(counts(&db).await, (1, 0));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn lost_reply_recovered_after_restart_without_resending(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&db, root.path(), Some(Scenario::LostReply)).await;
    let (code, result) = server.post("", sample()).await;
    assert_eq!(code, 202, "{result}");
    assert_eq!(result["status"], "unknown");
    let id = result["id"].as_str().unwrap();
    let original = server.bytes(&format!("/{id}/zip"), 200).await;
    server.bytes(&format!("/{id}/cdr"), 404).await;
    drop(server);
    let server = Server::start(&db, root.path(), Some(Scenario::LostReply)).await;
    assert_eq!(server.post("", sample()).await, (202, result.clone()));
    assert_eq!(
        server.post(&format!("/{id}/retry"), Value::Null).await.0,
        409
    );
    let (status, found) = server.post(&format!("/{id}/reconcile"), Value::Null).await;
    assert_eq!(status, 200, "{found}");
    assert_eq!(found["status"], "accepted");
    assert_eq!(found["attempt"], 1);
    assert_eq!(server.bytes(&format!("/{id}/zip"), 200).await, original);
    server.bytes(&format!("/{id}/cdr"), 200).await;
    assert_eq!(
        server.post(&format!("/{id}/reconcile"), Value::Null).await,
        (200, found)
    );
    assert_eq!(counts(&db).await, (1, 1));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn explicit_retry_reuses_saved_bytes_only_after_definite_fault(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&db, root.path(), Some(Scenario::FaultOnce)).await;
    let (_, result) = server.post("", sample()).await;
    assert_eq!(result["status"], "not_processed", "{result}");
    let id = result["id"].as_str().unwrap();
    let zip = server.bytes(&format!("/{id}/zip"), 200).await;
    assert_eq!(server.post("", sample()).await.1, result);
    let (_, success) = server.post(&format!("/{id}/retry"), Value::Null).await;
    assert_eq!(success["status"], "accepted", "{success}");
    assert_eq!(success["attempt"], 2);
    assert_eq!(zip, server.bytes(&format!("/{id}/zip"), 200).await);
    assert_eq!(counts(&db).await, (1, 0));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn cdr_decides_observations_and_rejection(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    for (number, scenario, status, key, code) in [
        (
            1,
            Scenario::Observe,
            "accepted_with_observations",
            "observations",
            "4252",
        ),
        (2, Scenario::Reject, "rejected", "reasons", "2335"),
    ] {
        let server = Server::start(&db, root.path(), Some(scenario)).await;
        let mut input = sample();
        input["number"] = json!(number);
        let (_, result) = server.post("", input).await;
        assert_eq!(result["status"], status, "{result}");
        assert_eq!(result["detail"][key][0]["code"], code);
        assert_eq!(result["cdr_available"], true);
        let id = result["id"].as_str().unwrap();
        assert_eq!(
            server.post(&format!("/{id}/retry"), Value::Null).await.0,
            409
        );
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn issuance_is_opt_in_authenticated_and_single_issuer(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(&db, root.path(), None).await;
    assert_eq!(
        server
            .client
            .post(&server.url)
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    drop(server);
    let server = Server::start(&db, root.path(), Some(Scenario::Accept)).await;
    assert_eq!(
        server
            .client
            .post(&server.url)
            .json(&sample())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        server
            .client
            .get(format!(
                "{}/00000000-0000-0000-0000-000000000000/cdr",
                server.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let mut input = sample();
    input["issuer"]["name"] = json!("Another test company");
    assert_eq!(server.post("", input).await.0, 422);
    let mut input = sample();
    input["lines"][0]["quantity"] = json!("0");
    assert_eq!(server.post("", input).await.0, 422);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM invoices")
            .fetch_one(&db)
            .await
            .unwrap(),
        0
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_archive_blocks_delivery_until_identical_replay(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("archive");
    let server = Server::start(&db, &store, Some(Scenario::Accept)).await;
    std::fs::remove_dir(&store).unwrap();
    let (code, failure) = server.post("", sample()).await;
    assert_eq!(code, 503);
    let id = failure["id"].as_str().unwrap();
    let saved = server.bytes(&format!("/{id}/zip"), 200).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM simulated_receipts")
            .fetch_one(&db)
            .await
            .unwrap(),
        0
    );
    std::fs::create_dir(&store).unwrap();
    let (status, accepted) = server.post("", sample()).await;
    assert_eq!(status, 200);
    assert_eq!(accepted["id"], id);
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(
        saved,
        std::fs::read(store.join(format!("{id}.submission.zip"))).unwrap()
    );
    assert_eq!(counts(&db).await, (1, 0));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn missing_receipt_never_unlocks_resubmission(db: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(&db, dir.path(), Some(Scenario::LostReply)).await;
    let (_, uncertain) = server.post("", sample()).await;
    let id = uncertain["id"].as_str().unwrap();
    // Model a crash just after claim and a lookup with no matching CDR.
    sqlx::query("UPDATE invoices SET status='submitting' WHERE document_id='F001-1'")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM simulated_receipts WHERE document_id='F001-1'")
        .execute(&db)
        .await
        .unwrap();
    let (code, waiting) = server.post(&format!("/{id}/reconcile"), Value::Null).await;
    assert_eq!(code, 202);
    assert_eq!(waiting["attempt"], 1);
    assert_eq!(waiting["cdr_available"], false);
    assert_eq!(
        server.post(&format!("/{id}/retry"), Value::Null).await.0,
        409
    );
    assert_eq!(server.post("", sample()).await.1, waiting);
}
