use std::sync::Arc;

use controller::account_controller::{self, Ctx};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let config = api::Config::from_env()?;
    let client = kube::Client::try_default().await?;
    tracing::info!(server = %config.multica_server_url, "multica-fleet controller starting");
    let ctx = Arc::new(Ctx { client, config });
    account_controller::run(ctx).await;
    Ok(())
}
