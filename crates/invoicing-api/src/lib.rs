//! Local drafts and optional simulated invoice delivery over loopback.
mod drafts;
mod identity;
mod invoices;
mod preflight;
mod records;
mod simulator;
pub use simulator::Scenario;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use invoicing_storage::ArtifactStore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use subtle::ConstantTimeEq;

struct Failure(StatusCode, Value);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<sqlx::Error> for Failure {
    fn from(_: sqlx::Error) -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"database_unavailable"}),
        )
    }
}

pub struct Config {
    issuer: String,
    token_hash: [u8; 32],
    mode: Mode,
}

enum Mode {
    Draft,
    Simulation(Scenario),
    Preflight(Arc<identity::BetaIdentity>),
}

impl Config {
    pub fn simulate(mut self, scenario: Scenario) -> Self {
        self.mode = Mode::Simulation(scenario);
        self
    }

    pub fn preflight(mut self, dir: &std::path::Path) -> Result<Self, &'static str> {
        let identity = identity::BetaIdentity::load(dir)?;
        if identity.ruc() != self.issuer {
            return Err("ISSUER_ID must match the preflight RUC");
        }
        self.mode = Mode::Preflight(Arc::new(identity));
        Ok(self)
    }

    pub fn new(issuer: String, token: String) -> Result<Self, &'static str> {
        if !(1..=64).contains(&issuer.len())
            || !issuer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid ISSUER_ID, use 1 to 64 ASCII letters, digits, - or _");
        }
        if !(32..=256).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("API_TOKEN must contain 32 to 256 visible ASCII characters");
        }
        Ok(Self {
            issuer,
            mode: Mode::Draft,
            token_hash: Sha256::digest(token.as_bytes()).into(),
        })
    }
}

type Store = Arc<dyn ArtifactStore>;

struct App {
    config: Config,
    db: PgPool,
    store: Store,
}

pub async fn router(config: Config, db: PgPool, store: Store) -> Result<Router, sqlx::Error> {
    sqlx::migrate!("../../migrations").run(&db).await?;
    sqlx::query("INSERT INTO installation (issuer) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(&config.issuer)
        .execute(&db)
        .await?;
    let current: String = sqlx::query_scalar("SELECT issuer FROM installation")
        .fetch_one(&db)
        .await?;
    if current != config.issuer {
        return Err(sqlx::Error::Configuration(
            "database already belongs to another issuer".into(),
        ));
    }
    let app = Arc::new(App { config, db, store });
    let mut routes = Router::new()
        .route("/api/v1/drafts", post(drafts::create))
        .route("/api/v1/drafts/{id}", get(drafts::get))
        .with_state(app.clone());
    let mode = match &app.config.mode {
        Mode::Simulation(scenario) => {
            let simulation = simulator::Simulation::start(app.db.clone(), *scenario).await?;
            routes = routes.merge(invoices::routes(app.clone(), simulation));
            "simulation"
        }
        Mode::Preflight(identity) => {
            routes = routes.merge(preflight::routes(identity.clone()));
            "beta_preflight"
        }
        Mode::Draft => "draft",
    };
    Ok(routes
        .layer(DefaultBodyLimit::max(128 * 1024))
        .route_layer(middleware::from_fn_with_state(app.clone(), authenticate))
        .route(
            "/health",
            get(move || async move { Json(json!({"status": "ok", "mode": mode})) }),
        ))
}

async fn authenticate(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let mut values = request.headers().get_all(AUTHORIZATION).iter();
    let valid = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && bool::from(
                    app.config
                        .token_hash
                        .ct_eq(&Sha256::digest(token.as_bytes())[..]),
                )
        });
    if !valid || values.next().is_some() {
        return (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "Bearer")],
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    next.run(request).await
}
