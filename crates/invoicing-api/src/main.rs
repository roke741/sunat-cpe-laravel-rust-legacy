use std::{env, error::Error, net::SocketAddr, sync::Arc};

use invoicing_api::{Config, router};
use invoicing_storage::LocalStore;
use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut config = Config::new(env::var("ISSUER_ID")?, env::var("API_TOKEN")?)?;
    let preflight = env::var_os("BETA_PREFLIGHT_DIR");
    if let Some(scenario) = env::var_os("SIMULATION_SCENARIO") {
        if preflight.is_some() {
            return Err("Choose either SIMULATION_SCENARIO or BETA_PREFLIGHT_DIR".into());
        }
        config = config.simulate(
            scenario
                .to_str()
                .ok_or("invalid simulator setting")?
                .parse()?,
        );
        println!("Local SOAP simulation enabled. All invoices and receipts are test data.");
    } else if let Some(dir) = preflight {
        config = config.preflight(std::path::Path::new(&dir))?;
        println!("Offline beta preflight enabled. No invoice will be transmitted or stored.");
    }
    let addr: SocketAddr = env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3087".into())
        .parse()?;
    if !addr.ip().is_loopback() {
        return Err("this experimental server requires a loopback address".into());
    }
    let store = LocalStore::new(env::var("STORAGE_PATH").unwrap_or_else(|_| "storage".into()))?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&env::var("DATABASE_URL")?)
        .await?;
    let app = router(config, pool, Arc::new(store)).await?;
    let listener = TcpListener::bind(addr).await?;
    println!("Local API at http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
