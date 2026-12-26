use std::sync::Arc;

use invoicing_api::{Config, router};
use invoicing_storage::LocalStore;
use laravel::axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const TOKEN: &str = "local-integration-tests-only-token";

fn sample() -> Value {
    serde_json::from_str(include_str!("../../../examples/draft.json")).unwrap()
}

async fn call(app: &Router, path: &str, data: Option<Value>, token: &str) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    let body = if let Some(data) = data {
        request = request
            .method("POST")
            .header("content-type", "application/json");
        Body::from(data.to_string())
    } else {
        Body::empty()
    };
    let res = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

const DRAFTS: &str = "/api/v1/drafts";

async fn setup(db: PgPool) -> (Router, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalStore::new(dir.path().join("store")).unwrap();
    let app = router(
        Config::new("demo".into(), TOKEN.into()).unwrap(),
        db,
        Arc::new(store),
    )
    .await
    .unwrap();
    (app, dir)
}

#[test]
fn refuses_empty_issuer_and_short_token() {
    assert!(Config::new("".into(), TOKEN.into()).is_err());
    assert!(Config::new("demo".into(), "short".into()).is_err());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn authenticated_and_single_issuer(db: PgPool) {
    let (app, dir) = setup(db.clone()).await;
    assert_eq!(call(&app, "/health", None, "").await.0, 200);
    assert_eq!(call(&app, DRAFTS, Some(sample()), "bad").await.0, 401);
    let path = "/api/v1/drafts/00000000-0000-0000-0000-000000000000";
    assert_eq!(call(&app, path, None, "bad").await.0, 401);
    assert_eq!(call(&app, path, None, TOKEN).await.0, 404);
    let other = Config::new("other".into(), TOKEN.into()).unwrap();
    assert!(matches!(
        router(other, db, Arc::new(LocalStore::new(dir.path()).unwrap())).await,
        Err(sqlx::Error::Configuration(_))
    ));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_requests_create_one_record_and_one_snapshot(db: PgPool) {
    let (app, dir) = setup(db.clone()).await;
    let (a, b) = tokio::join!(
        call(&app, DRAFTS, Some(sample()), TOKEN),
        call(&app, DRAFTS, Some(sample()), TOKEN)
    );
    assert!(matches!(
        (a.0, b.0),
        (StatusCode::CREATED, StatusCode::OK) | (StatusCode::OK, StatusCode::CREATED)
    ));
    assert_eq!(a.1, b.1);
    assert_eq!(a.1["totals"]["total"], "236.00");
    let id = a.1["id"].as_str().unwrap();
    let file = dir.path().join(format!("store/{id}.draft.json"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), a.1.to_string());
    let mut changed = sample();
    changed["sale"]["lines"][0]["quantity"] = json!("3");
    assert_eq!(call(&app, DRAFTS, Some(changed), TOKEN).await.0, 409);
    assert_eq!(
        call(&app, &format!("{DRAFTS}/{id}"), None, TOKEN).await,
        (StatusCode::OK, a.1)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM drafts")
            .fetch_one(&db)
            .await
            .unwrap(),
        1
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn rejects_invalid_input_before_reserving_a_number(db: PgPool) {
    let (app, _dir) = setup(db).await;
    let mut receipt = sample();
    receipt["type_code"] = json!("03");
    assert_eq!(
        call(&app, DRAFTS, Some(receipt.clone()), TOKEN).await.0,
        422
    );
    receipt["series"] = json!("B001");
    let mut invalid = receipt.clone();
    invalid["sale"]["lines"][0]["quantity"] = json!("0");
    let (status, body) = call(&app, DRAFTS, Some(invalid), TOKEN).await;
    assert_eq!(status, 422);
    assert_eq!(body["path"], "sale.lines[0].quantity");
    assert_eq!(call(&app, DRAFTS, Some(receipt), TOKEN).await.0, 201);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn retry_repairs_failed_snapshot_and_keeps_id(db: PgPool) {
    let (app, dir) = setup(db).await;
    let root = dir.path().join("store");
    std::fs::remove_dir(&root).unwrap();
    let (status, body) = call(&app, DRAFTS, Some(sample()), TOKEN).await;
    assert_eq!(status, 503);
    assert_eq!(body["error"], "snapshot_unavailable");
    std::fs::create_dir(&root).unwrap();
    let (status, replay) = call(&app, DRAFTS, Some(sample()), TOKEN).await;
    assert_eq!(status, 200);
    assert_eq!(replay["id"], body["id"]);
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}
