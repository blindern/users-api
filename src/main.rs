use anyhow::Result;
use tokio::{
    net::TcpListener,
    signal::{
        ctrl_c,
        unix::{SignalKind, signal},
    },
};
use tracing::info;
use users_api::{App, config::Config, router, telemetry};

#[tokio::main]
async fn main() -> Result<()> {
    let telemetry = telemetry::init()?;
    let app = App::new(Config::load()?)?;
    let listener = TcpListener::bind("0.0.0.0:8000").await?;
    info!("Listening on port 8000");

    // Without this, stopping the container takes 10 seconds and ends in a kill.
    let mut terminate = signal(SignalKind::terminate())?;
    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = ctrl_c() => {}
        }
    };
    axum::serve(listener, router(app)).with_graceful_shutdown(shutdown).await?;
    telemetry.shutdown();
    Ok(())
}
