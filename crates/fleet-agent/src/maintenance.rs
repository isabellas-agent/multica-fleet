//! Disk maintenance for the portal's machine page: workspace data, Docker prune, Nix GC.
//!
//! | Route | Purpose |
//! |---|---|
//! | `GET /v1/workspaces` | workspaces and task directories with size and in-use state |
//! | `POST /v1/workspaces/delete` | delete idle workspaces / task directories (`{"items":[{dir,task?,confirm}]}`) |
//! | `POST /v1/maintenance` | `{"action":"docker-prune"\|"nix-gc", ...}`: run the cleanup, return its output |
//!
//! Listing and deleting go through `workspaces_cli.py` (the web UI's `workspace_store`: never deletes
//! anything that is or looks in use). Docker and Nix commands are built here from a closed set of
//! actions and validated numbers; no part of the request becomes a shell word.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::AgentState;

/// Deleting a big workspace can take a while.
const DELETE_TIMEOUT: Duration = Duration::from_secs(300);
const LIST_TIMEOUT: Duration = Duration::from_secs(150);
const MAINTENANCE_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Maintenance {
    /// `docker system prune -f [-a] [--volumes] --filter until=<hours>h`
    DockerPrune {
        #[serde(default)]
        older_than_hours: u32,
        /// Also remove unused (not only dangling) images.
        #[serde(default)]
        all_images: bool,
        #[serde(default)]
        volumes: bool,
    },
    /// `nix-collect-garbage [--delete-older-than <days>d]`
    NixGc {
        #[serde(default)]
        older_than_days: u32,
    },
}

impl Maintenance {
    /// Program and arguments. Numbers only, so nothing from the request is interpreted by a shell.
    pub fn command(&self) -> (&'static str, Vec<String>) {
        match self {
            Maintenance::DockerPrune {
                older_than_hours,
                all_images,
                volumes,
            } => {
                let mut a = vec!["system".to_string(), "prune".into(), "-f".into()];
                if *all_images {
                    a.push("-a".into());
                }
                if *volumes {
                    a.push("--volumes".into());
                }
                if *older_than_hours > 0 {
                    a.push("--filter".into());
                    a.push(format!("until={older_than_hours}h"));
                }
                ("docker", a)
            }
            Maintenance::NixGc { older_than_days } => {
                let mut a = vec![];
                if *older_than_days > 0 {
                    a.push("--delete-older-than".into());
                    a.push(format!("{older_than_days}d"));
                }
                ("nix-collect-garbage", a)
            }
        }
    }
}

fn err(code: StatusCode, msg: impl ToString) -> Response {
    (code, Json(json!({"error": msg.to_string()}))).into_response()
}

async fn run_cli(
    script: &PathBuf,
    arg: &str,
    stdin: Option<String>,
    timeout: Duration,
) -> Result<Value, Response> {
    if !script.exists() {
        return Err(err(
            StatusCode::NOT_FOUND,
            format!("workspaces script missing: {}", script.display()),
        ));
    }
    let mut child = tokio::process::Command::new("python3")
        .arg(script)
        .arg(arg)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(stdin.unwrap_or_default().as_bytes()).await;
    }
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => serde_json::from_slice(&o.stdout).map_err(|e| {
            err(
                StatusCode::BAD_GATEWAY,
                format!("workspaces output is not JSON: {e}"),
            )
        }),
        Ok(Ok(o)) => Err(err(
            StatusCode::BAD_GATEWAY,
            format!(
                "workspaces script failed ({}): {}",
                o.status,
                String::from_utf8_lossy(&o.stderr)
                    .lines()
                    .last()
                    .unwrap_or_default()
            ),
        )),
        Ok(Err(e)) => Err(err(StatusCode::INTERNAL_SERVER_ERROR, e)),
        Err(_) => Err(err(
            StatusCode::GATEWAY_TIMEOUT,
            format!("timed out after {}s", timeout.as_secs()),
        )),
    }
}

pub async fn list(State(st): State<Arc<AgentState>>) -> Response {
    let Some(script) = &st.workspaces_script else {
        return err(StatusCode::NOT_FOUND, "workspace management is disabled");
    };
    match run_cli(script, "list", None, LIST_TIMEOUT).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

pub async fn delete(State(st): State<Arc<AgentState>>, Json(body): Json<Value>) -> Response {
    let Some(script) = &st.workspaces_script else {
        return err(StatusCode::NOT_FOUND, "workspace management is disabled");
    };
    match run_cli(script, "delete", Some(body.to_string()), DELETE_TIMEOUT).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

/// Last lines of command output (docker prune prints one line per removed object).
fn tail(text: &[u8], lines: usize) -> String {
    let s = String::from_utf8_lossy(text);
    let all: Vec<&str> = s.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

pub async fn maintenance(State(st): State<Arc<AgentState>>, Json(body): Json<Value>) -> Response {
    let Ok(action) = serde_json::from_value::<Maintenance>(body) else {
        return err(StatusCode::BAD_REQUEST, "unknown or invalid action");
    };
    let (program, args) = match &st.maintenance_programs {
        Some(dir) => {
            let (p, a) = action.command();
            (dir.join(p).to_string_lossy().into_owned(), a)
        }
        None => {
            let (p, a) = action.command();
            (p.to_string(), a)
        }
    };
    let run = tokio::process::Command::new(&program)
        .args(&args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(MAINTENANCE_TIMEOUT, run).await {
        Ok(Ok(o)) => {
            let ok = o.status.success();
            tracing::info!(%program, ?args, ok, "maintenance run");
            Json(json!({
                "ok": ok,
                "command": format!("{program} {}", args.join(" ")).trim().to_string(),
                "output": tail(&o.stdout, 40),
                "error": tail(&o.stderr, 20),
            }))
            .into_response()
        }
        Ok(Err(e)) => err(StatusCode::BAD_GATEWAY, format!("{program}: {e}")),
        Err(_) => err(StatusCode::GATEWAY_TIMEOUT, "timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_builds_commands() {
        let m: Maintenance = serde_json::from_value(
            json!({"action": "docker-prune", "older_than_hours": 72, "all_images": true}),
        )
        .unwrap();
        assert_eq!(
            m.command(),
            (
                "docker",
                ["system", "prune", "-f", "-a", "--filter", "until=72h"]
                    .map(String::from)
                    .to_vec()
            )
        );
        let m: Maintenance =
            serde_json::from_value(json!({"action": "nix-gc", "older_than_days": 14})).unwrap();
        assert_eq!(
            m.command(),
            (
                "nix-collect-garbage",
                ["--delete-older-than", "14d"].map(String::from).to_vec()
            )
        );
        assert!(serde_json::from_value::<Maintenance>(json!({"action": "rm"})).is_err());
        assert!(
            serde_json::from_value::<Maintenance>(
                json!({"action": "nix-gc", "older_than_days": "x; id"})
            )
            .is_err()
        );
    }
}
