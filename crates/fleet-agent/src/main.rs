use std::sync::Arc;
use std::time::Duration;

use fleet_agent::{AgentState, router, stats, terminal};
use tracing_subscriber::EnvFilter;

/// Environment: `FLEET_AGENT_TOKEN` or `FLEET_AGENT_TOKEN_FILE` (required),
/// `FLEET_AGENT_LISTEN` (default `0.0.0.0:8443`), `MULTICA_DAEMON_PORT` (default 19514),
/// `FLEET_AGENT_DISK_PATHS` (default `/home/agent,/data,/data/docker`), `FLEET_AGENT_HOME`
/// (default `$HOME`, else `/home/agent`), `FLEET_AGENT_SHELL` (default `/bin/bash -l`),
/// `FLEET_LOGIN_COMMANDS` (login allow-list, default none), `FLEET_SHELL_IDLE_TIMEOUT_SECONDS`
/// (default 1800), `FLEET_AGENT_USAGE_SCRIPT` (default the image's `usage_cli.py`; empty =
/// disabled), `FLEET_AGENT_USAGE_TIMEOUT_SECONDS` (default 25), `FLEET_AGENT_USAGE_CACHE_SECONDS`
/// (default 60), `FLEET_AGENT_STATS_SECONDS` (sample interval, default 5),
/// `FLEET_AGENT_STATS_HISTORY` (kept samples, default 180; 0 = no sampling).
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let token_env = env("FLEET_AGENT_TOKEN");
    let token_file = if token_env.is_none() {
        env("FLEET_AGENT_TOKEN_FILE")
    } else {
        None
    };
    let token = match (token_env, token_file.clone()) {
        (Some(t), _) => t,
        (None, Some(f)) => std::fs::read_to_string(&f)?.trim().to_string(),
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
    if let Some(file) = token_file {
        state.token_file = Some(file.into());
    }
    if let Some(home) = env("FLEET_AGENT_HOME").or_else(|| env("HOME")) {
        state.home = home.into();
    }
    if let Some(dir) = env("FLEET_AGENT_SUBSCRIPTIONS_DIR") {
        state.subscriptions_dir = dir.into();
    }
    if let Some(shell) = env("FLEET_AGENT_SHELL") {
        state.shell = shell.split_whitespace().map(String::from).collect();
    }
    state.login_commands =
        terminal::parse_login_commands(&env("FLEET_LOGIN_COMMANDS").unwrap_or_default());
    if let Some(secs) = env("FLEET_SHELL_IDLE_TIMEOUT_SECONDS") {
        state.idle_timeout = Duration::from_secs(secs.parse()?);
    }
    if let Some(script) = env("FLEET_AGENT_USAGE_SCRIPT") {
        state.usage_script = Some(script.into());
    } else if std::env::var("FLEET_AGENT_USAGE_SCRIPT").is_ok_and(|v| v.trim().is_empty()) {
        state.usage_script = None;
    }
    if let Some(secs) = env("FLEET_AGENT_USAGE_TIMEOUT_SECONDS") {
        state.usage_timeout = Duration::from_secs(secs.parse()?);
    }
    if let Some(secs) = env("FLEET_AGENT_USAGE_CACHE_SECONDS") {
        state.usage_cache_ttl = Duration::from_secs(secs.parse()?);
    }
    if let Some(script) = env("FLEET_AGENT_WORKSPACES_SCRIPT") {
        state.workspaces_script = Some(script.into());
    }
    let stats_secs: f64 = env("FLEET_AGENT_STATS_SECONDS")
        .map(|v| v.parse())
        .transpose()?
        .unwrap_or(5.0);
    let stats_history: usize = env("FLEET_AGENT_STATS_HISTORY")
        .map(|v| v.parse())
        .transpose()?
        .unwrap_or(180);
    if stats_history > 0 {
        let sampler = Arc::new(stats::Sampler::new(
            Duration::from_secs_f64(stats_secs.max(0.5)),
            stats_history,
        ));
        sampler.clone().spawn();
        state.stats = Some(sampler);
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
