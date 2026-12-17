//! fleet-agent: small server inside a machine pod (plan: Components L281–283, appendix L846–847).
//! Reachable only from the portal and controller (NetworkPolicy) and with the machine's token.
//!
//! | Route | Auth | Purpose |
//! |---|---|---|
//! | `GET /healthz` | no | liveness of fleet-agent itself |
//! | `GET /v1/status` | token | daemon `/health` (active tasks, runtimes, CLIs) |
//! | `POST /v1/drain` | token | daemon `/shutdown`: stop claiming, finish running tasks |
//! | `GET /v1/disk` | token | size/used/available of the machine's volumes |
//! | `GET /v1/usage` | token | usage statistics of the agent CLIs (Claude Code, OpenCode Go) |
//! | `GET /v1/tasks` | token | running agent CLI processes: task, issue, model, CPU, memory |
//! | `GET /v1/stats` | token | CPU, memory, processes and network with a short history ([`stats`]) |
//! | `GET /v1/terminal` | token | WebSocket terminal: shell or allowed login command ([`terminal`]) |
//! | `PUT /v1/files?path=` | token | upload a file into the home volume ([`files`]) |
//! | `GET /v1/login-file?cli=&sub=` | token | a CLI's login file (`auth.json` of codex/pi/omp) for a subscription |
//! | `GET /v1/login-files` | token | shared subscription login files: last refresh, expiry |
//! | `GET /v1/workspaces`, `POST /v1/workspaces/delete` | token | workspace data: list, delete idle ones ([`maintenance`]) |
//! | `POST /v1/maintenance` | token | Docker prune / Nix garbage collection ([`maintenance`]) |

pub mod files;
pub mod login_files;
pub mod maintenance;
pub mod stats;
pub mod terminal;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Value, json};

pub struct AgentState {
    pub token: String,
    /// When set, the bearer token is read from this file for every request, so rotating the
    /// mounted Secret reaches the running fleet-agent without a pod restart.
    pub token_file: Option<PathBuf>,
    /// e.g. `http://127.0.0.1:19514`
    pub daemon_url: String,
    /// Mount points reported by `/v1/disk`.
    pub disk_paths: Vec<String>,
    pub http: reqwest::Client,
    /// Working directory of terminals, root of uploads.
    pub home: PathBuf,
    /// Program of `mode=shell`.
    pub shell: Vec<String>,
    /// Login allow-list: name → argv ([`terminal::parse_login_commands`]).
    pub login_commands: BTreeMap<String, Vec<String>>,
    /// Terminals close after this long without input.
    pub idle_timeout: Duration,
    /// Python script behind `GET /v1/usage` (the web UI's collectors, see `usage_cli.py`).
    pub usage_script: Option<PathBuf>,
    /// How long one collection may take (it queries the providers' usage endpoints).
    pub usage_timeout: Duration,
    /// Cached collection result: (collected at, JSON), so reloads do not rescan transcripts.
    pub usage_cache: tokio::sync::Mutex<Option<(std::time::Instant, Value)>>,
    pub usage_cache_ttl: Duration,
    /// Python script behind `GET /v1/tasks` (`tasks_cli.py`: the web UI's process view).
    pub tasks_script: Option<PathBuf>,
    pub tasks_cache: tokio::sync::Mutex<Option<(std::time::Instant, Value)>>,
    /// Shared subscription login files (`/data/fleet-subscriptions`).
    pub subscriptions_dir: PathBuf,
    /// Python script behind the workspace routes (`workspaces_cli.py`).
    pub workspaces_script: Option<PathBuf>,
    /// Directory to resolve `docker` / `nix-collect-garbage` in (tests); `None` = `PATH`.
    pub maintenance_programs: Option<PathBuf>,
    /// Background sampler behind `GET /v1/stats`; `None` = empty answers (tests).
    pub stats: Option<Arc<stats::Sampler>>,
}

impl AgentState {
    pub fn new(token: String, daemon_url: String, disk_paths: Vec<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("http client");
        Self {
            token,
            token_file: None,
            daemon_url: daemon_url.trim_end_matches('/').into(),
            disk_paths,
            http,
            home: PathBuf::from("/home/agent"),
            shell: vec!["/bin/bash".into(), "-l".into()],
            login_commands: BTreeMap::new(),
            idle_timeout: Duration::from_secs(30 * 60),
            usage_script: Some("/usr/local/lib/multica-agent-runtime/webui/usage_cli.py".into()),
            usage_timeout: Duration::from_secs(25),
            usage_cache: tokio::sync::Mutex::new(None),
            usage_cache_ttl: Duration::from_secs(60),
            tasks_script: Some("/usr/local/lib/multica-agent-runtime/webui/tasks_cli.py".into()),
            tasks_cache: tokio::sync::Mutex::new(None),
            subscriptions_dir: PathBuf::from("/data/fleet-subscriptions"),
            workspaces_script: Some(
                "/usr/local/lib/multica-agent-runtime/webui/workspaces_cli.py".into(),
            ),
            maintenance_programs: None,
            stats: None,
        }
    }
}

pub fn router(state: Arc<AgentState>) -> Router {
    let v1 = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/drain", post(drain))
        .route("/v1/disk", get(disk))
        .route("/v1/usage", get(usage))
        .route("/v1/tasks", get(tasks))
        .route("/v1/stats", get(stats::stats))
        .route("/v1/terminal", get(terminal::terminal))
        .route(
            "/v1/files",
            put(files::put_file).layer(DefaultBodyLimit::max(files::MAX_UPLOAD)),
        )
        .route("/v1/login-file", get(files::get_login_file))
        .route("/v1/login-files", get(login_files::login_files))
        .route("/v1/workspaces", get(maintenance::list))
        .route("/v1/workspaces/delete", post(maintenance::delete))
        .route("/v1/maintenance", post(maintenance::maintenance))
        .route_layer(middleware::from_fn_with_state(state.clone(), auth));
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(v1)
        .with_state(state)
}

/// Constant-time comparison, so the token cannot be guessed byte by byte from timings.
fn token_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn auth(State(st): State<Arc<AgentState>>, req: Request, next: Next) -> Response {
    let given = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let expected = match &st.token_file {
        Some(path) => tokio::fs::read_to_string(path)
            .await
            .map(|t| t.trim().to_string())
            .unwrap_or_else(|_| st.token.clone()),
        None => st.token.clone(),
    };
    if expected.is_empty() || !token_eq(given.as_bytes(), expected.as_bytes()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    next.run(req).await
}

#[derive(Serialize)]
struct Status {
    /// The daemon answered `/health`.
    daemon_reachable: bool,
    active_task_count: Option<i64>,
    /// Full daemon health document (runtimes, agents, active and recent tasks).
    #[serde(skip_serializing_if = "Option::is_none")]
    daemon: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn status(State(st): State<Arc<AgentState>>) -> Json<Status> {
    let res = async {
        let r = st
            .http
            .get(format!("{}/health", st.daemon_url))
            .send()
            .await?;
        r.error_for_status()?.json::<Value>().await
    }
    .await;
    Json(match res {
        Ok(health) => Status {
            daemon_reachable: true,
            active_task_count: health.get("active_task_count").and_then(Value::as_i64),
            daemon: Some(health),
            error: None,
        },
        Err(e) => Status {
            daemon_reachable: false,
            active_task_count: None,
            daemon: None,
            error: Some(e.to_string()),
        },
    })
}

async fn drain(State(st): State<Arc<AgentState>>) -> Response {
    match st
        .http
        .post(format!("{}/shutdown", st.daemon_url))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {
            tracing::info!("drain requested: daemon stops claiming and finishes running tasks");
            (StatusCode::ACCEPTED, Json(json!({"status": "draining"}))).into_response()
        }
        Ok(r) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("daemon returned {}", r.status())})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct DiskUsage {
    pub path: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
}

/// Parses `df -B1 --output=target,size,used,avail` output.
pub fn parse_df(out: &str) -> Vec<DiskUsage> {
    out.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let n = f.len();
            if n < 4 {
                return None;
            }
            Some(DiskUsage {
                path: f[..n - 3].join(" "),
                size_bytes: f[n - 3].parse().ok()?,
                used_bytes: f[n - 2].parse().ok()?,
                avail_bytes: f[n - 1].parse().ok()?,
            })
        })
        .collect()
}

async fn disk(State(st): State<Arc<AgentState>>) -> Response {
    let paths: Vec<&String> = st
        .disk_paths
        .iter()
        .filter(|p| std::path::Path::new(p.as_str()).exists())
        .collect();
    if paths.is_empty() {
        return Json(Vec::<DiskUsage>::new()).into_response();
    }
    let out = tokio::process::Command::new("df")
        .args(["-B1", "--output=target,size,used,avail"])
        .args(&paths)
        .output()
        .await;
    match out {
        Ok(o) => Json(parse_df(&String::from_utf8_lossy(&o.stdout))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

/// Usage statistics collected on the machine by the ported web UI collectors
/// (`agents_info.py`): Claude Code transcripts + plan limits, OpenCode Go windows.
async fn usage(State(st): State<Arc<AgentState>>) -> Response {
    if st.usage_cache_ttl > Duration::ZERO
        && let Some((at, v)) = st.usage_cache.lock().await.clone()
        && at.elapsed() < st.usage_cache_ttl
    {
        return Json(v).into_response();
    }
    match run_script("usage", st.usage_script.as_ref(), st.usage_timeout).await {
        Ok(v) => {
            *st.usage_cache.lock().await = Some((std::time::Instant::now(), v.clone()));
            Json(v).into_response()
        }
        Err((code, msg)) => (code, Json(json!({"error": msg}))).into_response(),
    }
}

/// Agent CLIs running on the machine (the web UI's process view, `system_stats.agent_tasks`):
/// per task its CLI, model, issue/task ids, run time, CPU and memory of its process tree.
async fn tasks(State(st): State<Arc<AgentState>>) -> Response {
    if let Some((at, v)) = st.tasks_cache.lock().await.clone()
        && at.elapsed() < Duration::from_secs(4)
    {
        return Json(v).into_response();
    }
    match run_script("tasks", st.tasks_script.as_ref(), Duration::from_secs(10)).await {
        Ok(v) => {
            *st.tasks_cache.lock().await = Some((std::time::Instant::now(), v.clone()));
            Json(v).into_response()
        }
        Err((code, msg)) => (code, Json(json!({"error": msg}))).into_response(),
    }
}

/// Runs a collector script (`python3 <script>`) that prints one JSON document.
async fn run_script(
    what: &str,
    script: Option<&PathBuf>,
    timeout: Duration,
) -> Result<Value, (StatusCode, String)> {
    let Some(script) = script else {
        return Err((
            StatusCode::NOT_FOUND,
            format!("{what} collection is disabled"),
        ));
    };
    if !script.exists() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("{what} script missing: {}", script.display()),
        ));
    }
    let run = tokio::process::Command::new("python3")
        .arg(script)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(o)) if o.status.success() => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            serde_json::from_str::<Value>(&stdout).map_err(|e| {
                (
                    StatusCode::BAD_GATEWAY,
                    format!("{what} output is not JSON: {e}"),
                )
            })
        }
        Ok(Ok(o)) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            let tail: Vec<&str> = stderr.lines().rev().take(5).collect();
            let tail: String = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
            Err((
                StatusCode::BAD_GATEWAY,
                format!("{what} collection failed ({}): {tail}", o.status),
            ))
        }
        Ok(Err(e)) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
        Err(_) => Err((
            StatusCode::GATEWAY_TIMEOUT,
            format!("{what} collection timed out after {}s", timeout.as_secs()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn app(daemon: &str) -> Router {
        router(Arc::new(AgentState::new(
            "secret".into(),
            daemon.into(),
            vec!["/".into()],
        )))
    }

    async fn call(app: Router, m: &str, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(m).uri(uri);
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let resp = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn auth_required_except_healthz() {
        let (s, _) = call(app("http://127.0.0.1:9"), "GET", "/healthz", None).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = call(app("http://127.0.0.1:9"), "GET", "/v1/status", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _) = call(
            app("http://127.0.0.1:9"),
            "GET",
            "/v1/status",
            Some("wrong"),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn status_reports_daemon_health() {
        let daemon = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "daemon_id": "d1", "active_task_count": 2, "agents": ["claude"],
                "workspaces": [{"id": "ws", "runtimes": ["r1"]}]
            })))
            .mount(&daemon)
            .await;
        let (s, body) = call(app(&daemon.uri()), "GET", "/v1/status", Some("secret")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["daemon_reachable"], json!(true));
        assert_eq!(body["active_task_count"], json!(2));
        assert_eq!(body["daemon"]["workspaces"][0]["runtimes"][0], json!("r1"));
    }

    #[tokio::test]
    async fn status_when_daemon_is_down() {
        let (s, body) = call(
            app("http://127.0.0.1:9"),
            "GET",
            "/v1/status",
            Some("secret"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["daemon_reachable"], json!(false));
        assert!(body["error"].is_string());
    }

    #[tokio::test]
    async fn drain_posts_shutdown() {
        let daemon = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/shutdown"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"status": "shutting down"})),
            )
            .expect(1)
            .mount(&daemon)
            .await;
        let (s, body) = call(app(&daemon.uri()), "POST", "/v1/drain", Some("secret")).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        assert_eq!(body["status"], json!("draining"));
    }

    #[tokio::test]
    async fn disk_reports_root() {
        let (s, body) = call(app("http://127.0.0.1:9"), "GET", "/v1/disk", Some("secret")).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body[0]["path"], json!("/"));
        assert!(body[0]["size_bytes"].as_u64().unwrap() > 0);
    }

    #[test]
    fn df_parsing() {
        let out = "Mounted on        1B-blocks       Used      Avail\n/data   100 40 60\n/my dir 10 1 9\nbad\n";
        let d = parse_df(out);
        assert_eq!(d.len(), 2);
        assert_eq!(
            d[0],
            DiskUsage {
                path: "/data".into(),
                size_bytes: 100,
                used_bytes: 40,
                avail_bytes: 60
            }
        );
        assert_eq!(d[1].path, "/my dir");
    }

    #[test]
    fn token_compare() {
        assert!(token_eq(b"abc", b"abc"));
        assert!(!token_eq(b"abc", b"abd"));
        assert!(!token_eq(b"abc", b"ab"));
    }

    #[tokio::test]
    async fn token_file_is_reloaded_for_each_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, "old\n").unwrap();
        let mut state = AgentState::new("old".into(), "http://127.0.0.1:9".into(), vec![]);
        state.token_file = Some(path.clone());
        let app = router(Arc::new(state));

        let (s, _) = call(app.clone(), "GET", "/v1/status", Some("old")).await;
        assert_eq!(s, StatusCode::OK);
        std::fs::write(&path, "new\n").unwrap();
        let (s, _) = call(app.clone(), "GET", "/v1/status", Some("old")).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let (s, _) = call(app, "GET", "/v1/status", Some("new")).await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn usage_runs_the_script_and_caches_it() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("usage.py");
        std::fs::write(
            &script,
            "import json; print(json.dumps({'claude': {'login': {'logged_in': True}}}))\n",
        )
        .unwrap();
        let mut s = AgentState::new("secret".into(), "http://127.0.0.1:9".into(), vec![]);
        s.usage_script = Some(script.clone());
        let app = router(Arc::new(s));
        let (status, v) = call(app.clone(), "GET", "/v1/usage", Some("secret")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["claude"]["login"]["logged_in"], true);

        // the script is gone, but the cached answer is still served
        std::fs::remove_file(&script).unwrap();
        let (status, v) = call(app, "GET", "/v1/usage", Some("secret")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["claude"]["login"]["logged_in"], true);
    }

    #[tokio::test]
    async fn tasks_run_their_script() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("tasks.py");
        std::fs::write(
            &script,
            "import json; print(json.dumps({'tasks': [{'cli': 'claude', 'issue_id': 'i1'}]}))\n",
        )
        .unwrap();
        let mut s = AgentState::new("secret".into(), "http://127.0.0.1:9".into(), vec![]);
        s.tasks_script = Some(script);
        let (status, v) = call(router(Arc::new(s)), "GET", "/v1/tasks", Some("secret")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["tasks"][0]["cli"], "claude");
    }

    #[tokio::test]
    async fn usage_reports_a_missing_script() {
        let mut s = AgentState::new("secret".into(), "http://127.0.0.1:9".into(), vec![]);
        s.usage_script = Some("/nonexistent/usage_cli.py".into());
        let (status, v) = call(router(Arc::new(s)), "GET", "/v1/usage", Some("secret")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("usage script missing")
        );
        // without a token the route is still protected
        let (status, _) = call(
            router(Arc::new(AgentState::new(
                "secret".into(),
                "http://127.0.0.1:9".into(),
                vec![],
            ))),
            "GET",
            "/v1/usage",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn workspaces_and_maintenance_routes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ws.py");
        std::fs::write(
            &script,
            "import json, sys\nprint(json.dumps({'mode': sys.argv[1], 'stdin': sys.stdin.read()}))\n",
        )
        .unwrap();
        let docker = dir.path().join("docker");
        std::fs::write(&docker, "#!/bin/sh\necho \"args: $*\"\n").unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut s = AgentState::new("secret".into(), "http://127.0.0.1:9".into(), vec![]);
        s.workspaces_script = Some(script);
        s.maintenance_programs = Some(dir.path().into());
        let app = router(Arc::new(s));

        let (st, v) = call(app.clone(), "GET", "/v1/workspaces", Some("secret")).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["mode"], "list");
        let (st, _) = call(app.clone(), "POST", "/v1/workspaces/delete", None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        let req = Request::builder()
            .method("POST")
            .uri("/v1/maintenance")
            .header("authorization", "Bearer secret")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"action":"docker-prune","older_than_hours":24}"#,
            ))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["output"], "args: system prune -f --filter until=24h");

        let req = Request::builder()
            .method("POST")
            .uri("/v1/maintenance")
            .header("authorization", "Bearer secret")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"action":"rm"}"#))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}
