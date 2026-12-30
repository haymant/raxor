//! Vercel Rust runtime entrypoint (docs/SERVERLESS.md).
//! Same Axum router as local `raxor-server`; only transport
//! differs. State is Postgres; durable runs checkpoint events
//! to DB and reattach by replay — open-agents' durable
//! workflow split, without leaving Rust.
use tower::Layer;
use vercel_runtime::{axum::VercelLayer, run, Error};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let cfg = raxor_server::config::Config::from_env();
    let state = raxor_server::build_state(cfg)
        .await
        .expect("build_state");
    let app = raxor_server::router(state);
    run(VercelLayer::new().layer(app)).await
}
