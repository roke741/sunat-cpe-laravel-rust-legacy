//! Local drafts and optional simulated invoice delivery over loopback.
mod drafts;
mod identity;
mod invoices;
mod preflight;
mod records;
mod simulator;
pub use simulator::Scenario;

use std::{net::IpAddr, sync::Arc};

use invoicing_storage::ArtifactStore;
use laravel::axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
};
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
    bind_ip: Option<IpAddr>,
}

enum Mode {
    Draft,
    Simulation(Scenario),
    Preflight(Arc<identity::BetaIdentity>),
}

impl Config {
    pub fn bind_ip(mut self, ip: IpAddr) -> Result<Self, &'static str> {
        if !ip.is_loopback() {
            return Err("this experimental server requires a loopback address");
        }
        self.bind_ip = Some(ip);
        Ok(self)
    }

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
            bind_ip: None,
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
    let simulation = match &app.config.mode {
        Mode::Simulation(scenario) => {
            Some(simulator::Simulation::start(app.db.clone(), *scenario).await?)
        }
        _ => None,
    };
    let mode = match &app.config.mode {
        Mode::Simulation(_) => "simulation",
        Mode::Preflight(_) => "beta_preflight",
        Mode::Draft => "draft",
    };
    let token = ApiToken(app.config.token_hash);
    let mut hosts = vec!["localhost".into(), "127.0.0.1".into(), "[::1]".into()];
    if let Some(ip) = app.config.bind_ip {
        hosts.push(match ip {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        });
    }
    let state = app;
    let application = laravel::Application::configure()
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                route.get("/health", move || async move {
                    Json(json!({"status": "ok", "mode": mode}))
                });
            });
            routing.api(move |route| {
                let drafts_state = state.clone();
                route.post("/v1/drafts", move |body| async move {
                    http_response(drafts::create(State(drafts_state), body).await)
                });
                let drafts_state = state.clone();
                route.get("/v1/drafts/{id}", move |path| async move {
                    http_response(drafts::get(State(drafts_state), path).await)
                });
                if let Some(simulation) = simulation {
                    invoices::routes(route, state.clone(), simulation);
                }
                if let Mode::Preflight(identity) = &state.config.mode {
                    preflight::routes(route, identity.clone());
                }
            });
        })
        .with_middleware(move |middleware, _| {
            middleware.trust_hosts(hosts);
            middleware.api(|api| {
                api.append(token)
                    .append(laravel::http::middleware::LimitBody::bytes(128 * 1024));
            });
        })
        .try_create()
        .map_err(|_| {
            sqlx::Error::Configuration("Laravel application configuration failed".into())
        })?;
    application
        .boot()
        .await
        .map_err(|_| sqlx::Error::Configuration("Laravel application failed to boot".into()))?;
    Ok(application.into_router())
}

fn http_response(result: Result<impl IntoResponse, Failure>) -> Response {
    result.into_response()
}

struct ApiToken([u8; 32]);

impl laravel::http::Middleware for ApiToken {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: laravel::http::Next,
    ) -> laravel::Result<laravel::http::Response> {
        let mut values = request.headers().get_all(AUTHORIZATION).iter();
        let valid = values
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split_once(' '))
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && bool::from(self.0.ct_eq(&Sha256::digest(token.as_bytes())[..]))
            });
        if !valid || values.next().is_some() {
            return Ok(laravel::http::Response::from_http(
                (
                    StatusCode::UNAUTHORIZED,
                    [("www-authenticate", "Bearer")],
                    Json(json!({"error": "unauthorized"})),
                )
                    .into_response(),
            ));
        }
        Ok(next.run(request).await)
    }
}
