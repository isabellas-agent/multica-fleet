use std::sync::Arc;
use std::time::Duration;

use fleet_agent::{AgentState, router, terminal};
use tracing_subscriber::EnvFilter;

/// Environment: `FLEET_AGENT_TOKEN` or `FLEET_AGENT_TOKEN_FILE` (required),
/// `FLEET_AGENT_LISTEN` (default `0.0.0.0:8443`), `MULTICA_DAEMON_PORT` (default 19514),
/// `FLEET_AGENT_DISK_PATHS` (default `/home/agent,/data,/data/docker`), `FLEET_AGENT_HOME`
/// (default `$HOME`, else `/home/agent`), `FLEET_AGENT_SHELL` (default `/bin/bash -l`),
/// `FLEET_LOGIN_COMMANDS` (login allow-list, default none), `FLEET_SHELL_IDLE_TIMEOUT_SECONDS`
/// (default 1800).
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let token = match (env("FLEET_AGENT_TOKEN"), env("FLEET_AGENT_TOKEN_FILE")) {
        (Some(t), _) => t,
        (None, Some(f)) => std::fs::read_to_string(f)?.trim().to_string(),
        (None, None) => {
            return Err("FLEET_AGENT_TOKEN or FLEET_AGENT_TOKEN_FILE is required".into());
        }
    };
    let listen = env("FLEET_AGENT_LISTEN").unwrap_or_else(|| "0.0.0.0:8443".into());
    let port = env("MULTICA_DAEMON_PORT").unwrap_or_else(|| "19514".into());
    let disks =
        env("FLEET_AGENT_DISK_PATHS").unwrap_or_else(|| "/home/agent,/data,/data/docker".into());
    let mut state = AgentState::new(
        token,
        format!("http://127.0.0.1:{port}"),
        disks
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
    );
    if let Some(home) = env("FLEET_AGENT_HOME").or_else(|| env("HOME")) {
        state.home = home.into();
    }
    if let Some(shell) = env("FLEET_AGENT_SHELL") {
        state.shell = shell.split_whitespace().map(String::from).collect();
    }
    state.login_commands =
        terminal::parse_login_commands(&env("FLEET_LOGIN_COMMANDS").unwrap_or_default());
    if let Some(secs) = env("FLEET_SHELL_IDLE_TIMEOUT_SECONDS") {
        state.idle_timeout = Duration::from_secs(secs.parse()?);
    }
    let state = Arc::new(state);
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    tracing::info!(%listen, "fleet-agent listening");
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
