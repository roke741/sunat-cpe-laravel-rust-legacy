//! Launch the actual executable with a separate SQLx database and ephemeral TCP port.
mod support;
use invoicing_signing::SimulationIdentity;
use reqwest::{Client, Response};
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgPool};
use std::io::{Cursor, Read};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const TOKEN: &str = "binary-test-token-only-for-loopback-001";
const RUC: &str = "20123456786";
const TIMEOUT: Duration = Duration::from_secs(25);

fn sample() -> Value {
    serde_json::from_str(include_str!("../../../examples/invoice.json")).unwrap()
}

struct Api {
    process: Child,
    base: String,
    client: Client,
}

impl Api {
    async fn launch(db: &PgPool, store: &Path, dir: Option<&Path>) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_invoicing-api"));
        cmd.env_remove("BETA_PREFLIGHT_DIR")
            .env_remove("SIMULATION_SCENARIO")
            .env("APP_ENV", "production")
            .env("DATABASE_URL", db.connect_options().to_url_lossy().as_str())
            .env("STORAGE_PATH", store)
            .env("API_TOKEN", TOKEN)
            .env("BIND_ADDR", "127.0.0.1:0")
            .env("ISSUER_ID", RUC)
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = dir {
            cmd.env("BETA_PREFLIGHT_DIR", dir);
        } else {
            cmd.env("SIMULATION_SCENARIO", "lost_reply");
        }
        let mut process = cmd.spawn().unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let address = timeout(TIMEOUT, async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Some(address) = line.strip_prefix("Local API at http://127.0.0.1:") {
                    return address.parse::<u16>().unwrap();
                }
            }
            panic!("API exited before binding")
        })
        .await
        .unwrap();
        Self {
            process,
            base: format!("http://127.0.0.1:{address}"),
            client: Client::builder()
                .timeout(TIMEOUT)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    async fn post(&self, path: &str, input: Value, expected: u16) -> Value {
        let response = self
            .client
            .post(format!("{}/api/v1/{path}", self.base))
            .bearer_auth(TOKEN)
            .json(&input)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        response.json().await.unwrap()
    }

    async fn get(&self, path: &str) -> Response {
        self.client
            .get(format!("{}{path}", self.base))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
    }

    async fn stop(mut self) {
        self.process.kill().await.unwrap();
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn binary_restart_recovers_the_same_signed_invoice(db: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let api = Api::launch(&db, dir.path(), None).await;
    let mut input = sample();
    input["lines"][0]["description"] = json!("  Synthetic item  ");
    let result = api.post("invoices", input.clone(), 202).await;
    assert_eq!(result["status"], "unknown");
    let id = result["id"].as_str().unwrap();
    let path = format!("invoices/{id}");
    let zip_path = format!("/api/v1/{path}/zip");
    let zip = api.get(&zip_path).await.bytes().await.unwrap();
    api.stop().await;

    let api = Api::launch(&db, dir.path(), None).await;
    assert_eq!(api.post("invoices", input, 202).await, result);
    api.post(&format!("{path}/retry"), Value::Null, 409).await;
    let final_state = api
        .post(&format!("{path}/reconcile"), Value::Null, 200)
        .await;
    assert_eq!(final_state["status"], "accepted");
    assert_eq!(final_state["attempt"], 1);
    assert_eq!(api.get(&zip_path).await.bytes().await.unwrap(), zip);
    let receipt = api
        .get(&format!("/api/v1/{path}/cdr"))
        .await
        .bytes()
        .await
        .unwrap();
    let xml = api
        .get(&format!("/api/v1/{path}/xml"))
        .await
        .bytes()
        .await
        .unwrap();
    let mut archived = Vec::new();
    let mut archive = zip::ZipArchive::new(Cursor::new(&zip)).unwrap();
    assert_eq!(archive.len(), 1);
    archive
        .by_name("20123456786-01-F001-1.xml")
        .unwrap()
        .read_to_end(&mut archived)
        .unwrap();
    assert_eq!(archived, xml);
    assert!(
        std::str::from_utf8(&xml)
            .unwrap()
            .contains(">  Synthetic item  <")
    );
    support::check_download(&xml);
    support::check_schema(dir.path(), "Invoice", &xml);
    let cdr = invoicing_ubl::parse_cdr_zip(&receipt, "F001-1").unwrap();
    assert_eq!(cdr.response_code, "0");
    support::check_schema(dir.path(), "ApplicationResponse", cdr.xml.as_bytes());
    assert_eq!(
        fs::read(dir.path().join(format!("{id}.cdr.zip"))).unwrap(),
        receipt
    );
    let evidence: (i32, i32, bool, bool) = sqlx::query_as(
        "SELECT submissions,lookups,i.cdr=s.cdr,i.cdr=$1 FROM invoices i
         JOIN simulated_receipts s USING(document_id) WHERE i.document_id='F001-1'",
    )
    .bind(receipt.as_ref())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(evidence, (1, 1, true, true));
    api.stop().await;
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn binary_preflight_signs_and_prepares_without_storing_an_invoice(db: PgPool) {
    let identity = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let demo = SimulationIdentity::generate().unwrap();
    let (pfx, pass) = demo.test_pkcs12();
    for (name, bytes) in [
        ("ruc", RUC.as_bytes()),
        ("user", b"OFFLINE"),
        ("password", b"sample<&only"),
        ("signing.p12", pfx),
        ("signing.password", pass.as_bytes()),
    ] {
        let path = identity.path().join(name);
        fs::write(&path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    assert!(
        invoicing_api::Config::new("demo".into(), TOKEN.into())
            .unwrap()
            .preflight(identity.path())
            .is_err()
    );
    let api = Api::launch(&db, storage.path(), Some(identity.path())).await;
    let health: Value = api.get("/health").await.json().await.unwrap();
    assert_eq!(health["mode"], "beta_preflight");
    let wrong_host = api
        .client
        .get(format!("{}/health", api.base))
        .header("Host", "outside.example")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_host.status(), 400);
    let path = "beta/preflight";
    let unauth = api
        .client
        .post(format!("{}/api/v1/{path}", api.base))
        .json(&sample())
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
    let mut oversized = sample();
    oversized["lines"][0]["description"] = json!("x".repeat(128 * 1024));
    let oversized = api
        .client
        .post(format!("{}/api/v1/{path}", api.base))
        .bearer_auth(TOKEN)
        .json(&oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), 413);
    let mut other = sample();
    other["issuer"]["ruc"] = json!("20987654326");
    assert_eq!(api.post(path, other, 422).await["error"], "issuer_mismatch");
    let check = api.post(path, sample(), 200).await;
    assert_eq!(check["status"], "prepared");
    assert_eq!(check["sent"], false);
    assert_eq!(check["total"], "236.00");
    assert_eq!(check["operation"], "sendBill");
    assert_eq!(
        check["endpoint"],
        "https://e-beta.sunat.gob.pe/ol-ti-itcpfegem-beta/billService"
    );
    assert!(check["zip_bytes"].as_u64().unwrap() > 0);
    for sensitive in ["sample", "OFFLINE", "UsernameToken", "contentFile", RUC] {
        assert!(!check.to_string().contains(sensitive));
    }
    let disabled = api
        .client
        .post(format!("{}/api/v1/invoices", api.base))
        .bearer_auth(TOKEN)
        .json(&sample())
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.status(), 404);
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM invoices), (SELECT count(*) FROM simulated_receipts)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0));
    assert_eq!(fs::read_dir(storage.path()).unwrap().count(), 0);
    api.stop().await;
}

#[tokio::test]
async fn incompatible_modes_fail_before_opening_the_database() {
    let output = Command::new(env!("CARGO_BIN_EXE_invoicing-api"))
        .env("ISSUER_ID", RUC)
        .env("API_TOKEN", TOKEN)
        .env("BETA_PREFLIGHT_DIR", "unused")
        .env("SIMULATION_SCENARIO", "accept")
        .env_remove("DATABASE_URL")
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Choose either SIMULATION_SCENARIO or BETA_PREFLIGHT_DIR")
    );
}
