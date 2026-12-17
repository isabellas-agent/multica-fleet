use std::sync::Arc;
use std::time::Duration;

use controller::{Ctx, account_controller, machine_controller};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config = api::Config::from_env()?;
    let client = kube::Client::try_default().await?;
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()?;
    tracing::info!(server = %config.multica_server_url, "multica-fleet controller starting");
    if let Some(w) = multica_client::check_server_version(&http, &config.multica_server_url).await {
        tracing::warn!("{w}");
    }
    let agent_key = config.read_agent_key()?;
    let metrics = Arc::new(controller::metrics::Metrics::default());
    let listen = config.controller_listen.clone();
    let ctx = Arc::new(Ctx {
        client,
        config,
        http,
        agent_key,
        metrics: metrics.clone(),
        backup_kinds: Default::default(),
    });
    // The health/metrics server ends only with an error (port taken): fail the process then.
    let server = tokio::spawn(controller::metrics::serve(listen, metrics));
    tokio::select! {
        _ = async {
            tokio::join!(
                account_controller::run(ctx.clone()),
                machine_controller::run(ctx)
            )
        } => Ok(()),
        r = server => match r {
            Ok(Err(e)) => Err(format!("health/metrics server: {e}").into()),
            _ => Err("health/metrics server stopped".into()),
        },
    }
}
