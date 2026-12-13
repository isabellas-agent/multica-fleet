//! The few Multica REST calls multica-fleet makes with a user's personal access key
//! (plan appendix "Multica interfaces used", main.typ L840–849; shapes from Multica v0.15.0
//! `server/internal/handler`). Workspace-scoped calls send `X-Workspace-ID`.

use std::collections::BTreeMap;
use std::error::Error as _;
use std::fmt;
use std::time::Duration;

use reqwest::{Method, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug)]
pub enum Error {
    /// Network or decoding error.
    Http(reqwest::Error),
    /// Non-success status with the server's `error` message if any.
    Api { status: StatusCode, message: String },
}

impl Error {
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Http(e) => e.status(),
            Self::Api { status, .. } => Some(*status),
        }
    }
    /// The key is invalid or expired.
    pub fn is_unauthorized(&self) -> bool {
        self.status() == Some(StatusCode::UNAUTHORIZED)
    }

    /// No HTTP answer at all: connect failure, timeout, connection reset.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Http(e) if e.status().is_none() && !e.is_decode())
    }

    /// Short, user-facing reason for an unreachable server ("timed out", "connection refused", …).
    pub fn reason(&self) -> String {
        match self {
            Self::Http(e) if e.is_timeout() => "no answer in time (timed out)".into(),
            Self::Http(e) => {
                // reqwest's own message is "error sending request"; the cause is in the chain
                let mut cause: Option<&dyn std::error::Error> = e.source();
                let mut last = None;
                while let Some(c) = cause {
                    last = Some(c.to_string());
                    cause = c.source();
                }
                let kind = if e.is_connect() {
                    "could not connect"
                } else {
                    "request failed"
                };
                match last {
                    Some(l) => format!("{kind}: {l}"),
                    None => kind.to_string(),
                }
            }
            Self::Api { status, message } => format!("{status}: {message}"),
        }
    }
}

/// Multica version whose handlers this client follows (and whose daemon the machine image ships).
pub const MULTICA_VERSION: &str = "0.15.0";

#[derive(Deserialize)]
struct ServerConfig {
    #[serde(default)]
    server_version: Option<String>,
}

/// `GET /api/config` (no key needed): the server's version, `None` if it does not say (dev build).
pub async fn server_version(http: &reqwest::Client, base_url: &str) -> Result<Option<String>> {
    let url = format!("{}/api/config", base_url.trim_end_matches('/'));
    let resp = Client::send(http.get(url)).await?;
    let c: ServerConfig = resp.json().await?;
    Ok(c.server_version.filter(|v| !v.trim().is_empty()))
}

/// `a < b` for versions like `v0.14.3` / `0.15.0` (leading `v`, pre-release suffix ignored).
pub fn version_older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.trim()
            .trim_start_matches('v')
            .split(['-', '+'])
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    parts(a) < parts(b)
}

/// Startup check: warns when the server is older than [`MULTICA_VERSION`] or unreachable.
/// Returns the message it logged (tests).
pub async fn check_server_version(http: &reqwest::Client, base_url: &str) -> Option<String> {
    let msg = match server_version(http, base_url).await {
        Ok(Some(v)) if version_older(&v, MULTICA_VERSION) => format!(
            "Multica server at {base_url} is {v}, older than {MULTICA_VERSION} that multica-fleet \
             and its machine image need: upgrade the server"
        ),
        Ok(_) => return None,
        Err(e) => format!("Multica server at {base_url}: version check failed: {e}"),
    };
    Some(msg)
}

/// Connect timeout for [`http_client`].
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Whole-request timeout for [`http_client`].
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A `reqwest::Client` with connect and request timeouts, so a dropped connection (e.g. a
/// NetworkPolicy silently dropping the SYN) fails fast instead of hanging the caller.
pub fn http_client(connect: Duration, request: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(connect)
        .timeout(request)
        .build()
        .expect("reqwest client")
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(_) => write!(f, "multica request failed: {}", self.reason()),
            Self::Api { status, message } => write!(f, "multica returned {status}: {message}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `GET /api/me`
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Me {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
}

/// Element of `GET /api/workspaces`
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub slug: String,
}

/// Element of `GET /api/runtimes` (`AgentRuntimeResponse`)
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Runtime {
    pub id: String,
    pub workspace_id: String,
    #[serde(default)]
    pub daemon_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub custom_name: Option<String>,
    #[serde(default)]
    pub provider: String,
    /// The daemon's device name (`MULTICA_DAEMON_DEVICE_NAME`).
    #[serde(default)]
    pub device_info: String,
    /// `online` / `offline`
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub owner_id: Option<String>,
    /// `private` / `public`
    #[serde(default)]
    pub visibility: String,
    #[serde(default)]
    pub shared_with: Vec<String>,
    #[serde(default)]
    pub max_concurrent_tasks: Option<i32>,
    #[serde(default)]
    pub last_seen_at: Option<String>,
}

/// `PATCH /api/runtimes/{id}`: only set fields change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RuntimeUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_with: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_tasks: Option<i32>,
}

/// Element of `GET /api/agents` (`AgentResponse`); fields the portal does not model stay in `extra`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Agent {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    #[serde(default)]
    pub runtime_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub description: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// `POST /api/agents` (subset of `CreateAgentRequest`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct NewAgent {
    pub name: String,
    pub runtime_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub visibility: String,
}

#[derive(Deserialize, Serialize)]
struct AgentEnv {
    custom_env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct ApiError {
    error: String,
}

/// Client for one Multica server and one personal access key.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    key: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn new(base_url: &str, key: impl Into<String>) -> Self {
        Self::with_http(http_client(CONNECT_TIMEOUT, REQUEST_TIMEOUT), base_url, key)
    }

    /// Shares one `reqwest::Client` (connection pool) across users.
    pub fn with_http(http: reqwest::Client, base_url: &str, key: impl Into<String>) -> Self {
        Self {
            http,
            base: base_url.trim_end_matches('/').to_string(),
            key: key.into(),
        }
    }

    fn req(&self, method: Method, path: &str, workspace: Option<&str>) -> RequestBuilder {
        let r = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.key);
        match workspace {
            Some(ws) => r.header("X-Workspace-ID", ws),
            None => r,
        }
    }

    async fn send(rb: RequestBuilder) -> Result<reqwest::Response> {
        let resp = rb.send().await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().await.unwrap_or_default();
        let message = serde_json::from_str::<ApiError>(&body)
            .map(|e| e.error)
            .unwrap_or(body);
        Err(Error::Api { status, message })
    }

    async fn json<T: DeserializeOwned>(rb: RequestBuilder) -> Result<T> {
        Ok(Self::send(rb).await?.json().await?)
    }

    pub async fn me(&self) -> Result<Me> {
        Self::json(self.req(Method::GET, "/api/me", None)).await
    }

    pub async fn workspaces(&self) -> Result<Vec<Workspace>> {
        Self::json(self.req(Method::GET, "/api/workspaces", None)).await
    }

    /// Runtimes the key's user owns in a workspace (`?owner=me`).
    pub async fn my_runtimes(&self, workspace: &str) -> Result<Vec<Runtime>> {
        Self::json(self.req(Method::GET, "/api/runtimes?owner=me", Some(workspace))).await
    }

    pub async fn update_runtime(
        &self,
        workspace: &str,
        id: &str,
        update: &RuntimeUpdate,
    ) -> Result<Runtime> {
        Self::json(
            self.req(
                Method::PATCH,
                &format!("/api/runtimes/{id}"),
                Some(workspace),
            )
            .json(update),
        )
        .await
    }

    pub async fn delete_runtime(&self, workspace: &str, id: &str) -> Result<()> {
        Self::send(self.req(
            Method::DELETE,
            &format!("/api/runtimes/{id}"),
            Some(workspace),
        ))
        .await?;
        Ok(())
    }

    pub async fn agents(&self, workspace: &str) -> Result<Vec<Agent>> {
        Self::json(self.req(Method::GET, "/api/agents", Some(workspace))).await
    }

    pub async fn create_agent(&self, workspace: &str, agent: &NewAgent) -> Result<Agent> {
        Self::json(
            self.req(Method::POST, "/api/agents", Some(workspace))
                .json(agent),
        )
        .await
    }

    /// `PUT /api/agents/{id}` with a partial JSON object (e.g. `{"runtime_id": "..."}`).
    pub async fn update_agent(&self, workspace: &str, id: &str, patch: &Value) -> Result<Agent> {
        Self::json(
            self.req(Method::PUT, &format!("/api/agents/{id}"), Some(workspace))
                .json(patch),
        )
        .await
    }

    pub async fn agent_env(&self, workspace: &str, id: &str) -> Result<BTreeMap<String, String>> {
        let env: AgentEnv = Self::json(self.req(
            Method::GET,
            &format!("/api/agents/{id}/env"),
            Some(workspace),
        ))
        .await?;
        Ok(env.custom_env)
    }

    pub async fn set_agent_env(
        &self,
        workspace: &str,
        id: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<()> {
        let body = AgentEnv {
            custom_env: env.clone(),
        };
        Self::send(
            self.req(
                Method::PUT,
                &format!("/api/agents/{id}/env"),
                Some(workspace),
            )
            .json(&body),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn setup() -> (MockServer, Client) {
        let server = MockServer::start().await;
        let client = Client::new(&format!("{}/", server.uri()), "mul_key");
        (server, client)
    }

    #[tokio::test]
    async fn me_sends_bearer_key() {
        let (server, client) = setup().await;
        Mock::given(method("GET"))
            .and(path("/api/me"))
            .and(header("authorization", "Bearer mul_key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"id": "u1", "name": "Alice", "email": "a@example", "avatar_url": null}),
            ))
            .mount(&server)
            .await;
        let me = client.me().await.unwrap();
        assert_eq!(me.id, "u1");
        assert_eq!(me.email, "a@example");
    }

    #[test]
    fn versions() {
        assert!(version_older("v0.14.3", "0.15.0"));
        assert!(!version_older("v0.15.0", "0.15.0"));
        assert!(!version_older("0.15.1-rc1", "0.15.0"));
        assert!(!version_older("1.0.0", "0.15.0"));
    }

    #[tokio::test]
    async fn server_version_check() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/config"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"server_version": "v0.14.3"})),
            )
            .mount(&server)
            .await;
        let http = http_client(CONNECT_TIMEOUT, REQUEST_TIMEOUT);
        let msg = check_server_version(&http, &server.uri()).await.unwrap();
        assert!(msg.contains("v0.14.3, older than 0.15.0"), "{msg}");
        let down = check_server_version(&http, "http://127.0.0.1:9")
            .await
            .unwrap();
        assert!(down.contains("version check failed"), "{down}");
    }

    #[tokio::test]
    async fn slow_server_times_out() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/me"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id": "u1"}))
                    .set_delay(Duration::from_secs(5)),
            )
            .mount(&server)
            .await;
        let http = http_client(Duration::from_millis(200), Duration::from_millis(200));
        let client = Client::with_http(http, &server.uri(), "mul_key");
        let start = std::time::Instant::now();
        let e = client.me().await.unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(e.is_unreachable());
        assert!(e.reason().contains("timed out"), "{}", e.reason());
    }

    #[tokio::test]
    async fn refused_connection_is_unreachable_with_a_reason() {
        let client = Client::new("http://127.0.0.1:9", "mul_key");
        let e = client.me().await.unwrap_err();
        assert!(e.is_unreachable());
        assert!(
            e.reason().starts_with("could not connect"),
            "{}",
            e.reason()
        );
    }

    #[tokio::test]
    async fn unauthorized_carries_server_message() {
        let (server, client) = setup().await;
        Mock::given(path("/api/me"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({"error": "user not found"})),
            )
            .mount(&server)
            .await;
        let e = client.me().await.unwrap_err();
        assert!(e.is_unauthorized());
        assert!(e.to_string().contains("user not found"), "{e}");
    }

    #[tokio::test]
    async fn runtimes_are_workspace_scoped() {
        let (server, client) = setup().await;
        Mock::given(method("GET"))
            .and(path("/api/runtimes"))
            .and(query_param("owner", "me"))
            .and(header("x-workspace-id", "ws1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "id": "r1", "workspace_id": "ws1", "daemon_id": "d1", "name": "alice · web",
                "custom_name": null, "runtime_mode": "local", "provider": "claude", "status": "online",
                "owner_id": "u1", "visibility": "private", "shared_with": [], "max_concurrent_tasks": 4,
                "created_at": "x", "updated_at": "x"
            }])))
            .mount(&server)
            .await;
        let rts = client.my_runtimes("ws1").await.unwrap();
        assert_eq!(rts[0].provider, "claude");
        assert_eq!(rts[0].daemon_id.as_deref(), Some("d1"));
    }

    #[tokio::test]
    async fn update_runtime_sends_only_set_fields() {
        let (server, client) = setup().await;
        Mock::given(method("PATCH"))
            .and(path("/api/runtimes/r1"))
            .and(body_json(json!({"visibility": "private", "shared_with": ["u2"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "r1", "workspace_id": "ws1", "name": "n", "visibility": "private", "shared_with": ["u2"]
            })))
            .mount(&server)
            .await;
        let upd = RuntimeUpdate {
            visibility: Some("private".into()),
            shared_with: Some(vec!["u2".into()]),
            ..Default::default()
        };
        let rt = client.update_runtime("ws1", "r1", &upd).await.unwrap();
        assert_eq!(rt.shared_with, ["u2"]);
    }

    #[tokio::test]
    async fn delete_runtime_conflict_is_an_error() {
        let (server, client) = setup().await;
        Mock::given(method("DELETE"))
            .and(path("/api/runtimes/r1"))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({"error": "agents bound"})),
            )
            .mount(&server)
            .await;
        let e = client.delete_runtime("ws1", "r1").await.unwrap_err();
        assert_eq!(e.status(), Some(StatusCode::CONFLICT));
    }

    #[tokio::test]
    async fn agents_and_env() {
        let (server, client) = setup().await;
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "id": "a1", "workspace_id": "ws1", "name": "coder", "runtime_id": "r1",
                "model": "opus", "runtime_bound": true
            }])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/agents"))
            .and(body_json(json!({"name": "new", "runtime_id": "r1"})))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                json!({"id": "a2", "workspace_id": "ws1", "name": "new", "runtime_id": "r1"}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/agents/a1/env"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"agent_id": "a1", "custom_env": {"AGENT_ENV_PROFILE": "gitea"}}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/agents/a1/env"))
            .and(body_json(
                json!({"custom_env": {"AGENT_ENV_PROFILE": "docs"}}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"agent_id": "a1", "custom_env": {"AGENT_ENV_PROFILE": "docs"}}),
            ))
            .mount(&server)
            .await;

        let agents = client.agents("ws1").await.unwrap();
        assert_eq!(agents[0].runtime_id, "r1");
        assert_eq!(agents[0].extra["runtime_bound"], json!(true));
        let new = NewAgent {
            name: "new".into(),
            runtime_id: "r1".into(),
            ..Default::default()
        };
        assert_eq!(client.create_agent("ws1", &new).await.unwrap().id, "a2");
        let env = client.agent_env("ws1", "a1").await.unwrap();
        assert_eq!(env["AGENT_ENV_PROFILE"], "gitea");
        let env = BTreeMap::from([("AGENT_ENV_PROFILE".to_string(), "docs".to_string())]);
        client.set_agent_env("ws1", "a1", &env).await.unwrap();
    }
}
