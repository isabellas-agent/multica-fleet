//! Usage statistics page: a small plugin system for "how much of my plan did I burn".
//!
//! Every plugin is a declarative entry in `FLEET_PORTAL_USAGE_FILE` (chart `portal.usage`), so a new
//! provider needs no code:
//!
//! ```yaml
//! plugins:
//!   - id: claude-code              # URL slug and stable id
//!     title: Claude Code
//!     tokenSet: claude             # token set on the Tokens page (Secret tok-<account>-claude)
//!     tokenKey: CLAUDE_CODE_OAUTH_TOKEN
//!     url: https://api.anthropic.com/api/oauth/usage
//!     headers: {anthropic-beta: oauth-2025-04-20}
//!     windows:
//!       - {label: 5 hours, path: /five_hour, used: utilization, resetsAt: resets_at}
//!       - {label: 7 days, path: /seven_day, used: utilization, resetsAt: resets_at}
//! ```
//!
//! The portal reads the token from the account's token set (the value never leaves the server, the
//! token is only sent to the plugin's URL) and maps the JSON answer with those field names. A
//! plugin without `url` is listed but shown as "not configured" — that is how a provider whose
//! endpoint an admin still has to fill in appears.
//!
//! Built-in defaults cover Claude Code (Anthropic's OAuth usage endpoint, the same numbers the
//! Claude Code status line shows). More providers = one more list entry.

use std::collections::BTreeMap;

use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use k8s_openapi::api::core::v1::Secret;
use kube::{Api, ResourceExt};
use serde::Deserialize;
use serde_json::Value;

use api::SYSTEM_NAMESPACE;

use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new().route("/usage", get(page_handler))
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Plugin {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Name of a token set on the Tokens page.
    #[serde(default)]
    pub token_set: String,
    /// Variable inside that token set.
    #[serde(default)]
    pub token_key: String,
    /// Empty = not configured (shown in the list, no request).
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub windows: Vec<Window>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub label: String,
    /// JSON pointer to the object with the numbers, e.g. `/five_hour` (empty = the whole answer).
    #[serde(default)]
    pub path: String,
    /// Field with the consumed amount or percentage (default `utilization`).
    #[serde(default = "default_used")]
    pub used: String,
    /// Field with the total; without it `used` is a percentage already.
    #[serde(default)]
    pub limit: Option<String>,
    #[serde(default)]
    pub resets_at: Option<String>,
}

fn default_used() -> String {
    "utilization".to_string()
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    plugins: Vec<Plugin>,
}

pub fn parse(yaml: &str) -> Result<Vec<Plugin>, String> {
    let f: File = serde_yaml::from_str(yaml).map_err(|e| e.to_string())?;
    Ok(f.plugins)
}

/// Built-in defaults: Claude Code works out of the box; the OpenCode Go entry is a template whose
/// `url` an admin fills in (the provider does not document a usage endpoint).
pub fn defaults() -> Vec<Plugin> {
    parse(
        r#"
plugins:
  - id: claude-code
    title: Claude Code
    description: Limits of the Claude Code subscription (5-hour and weekly windows).
    tokenSet: claude
    tokenKey: CLAUDE_CODE_OAUTH_TOKEN
    url: https://api.anthropic.com/api/oauth/usage
    headers: {anthropic-beta: oauth-2025-04-20}
    windows:
      - {label: 5 hours, path: /five_hour, used: utilization, resetsAt: resets_at}
      - {label: 7 days, path: /seven_day, used: utilization, resetsAt: resets_at}
      - {label: 7 days (Opus), path: /seven_day_opus, used: utilization, resetsAt: resets_at}
  - id: opencode-go
    title: OpenCode Go
    description: Set the usage endpoint in the portal.usage values to enable this plugin.
    tokenSet: opencode
    tokenKey: OPENCODE_API_KEY
    url: ""
    windows:
      - {label: 5 hours, path: /five_hour, used: utilization, resetsAt: resets_at}
      - {label: 7 days, path: /seven_day, used: utilization, resetsAt: resets_at}
"#,
    )
    .expect("built-in usage plugins parse")
}

/// Plugins from the file if there is one, else the built-in defaults.
pub fn load(file: Option<&str>) -> Result<Vec<Plugin>, String> {
    match file {
        Some(path) => parse(&std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?),
        None => Ok(defaults()),
    }
}

/// One window of a plugin's answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub label: String,
    /// 0–100, `None` when the answer has no number for this window (e.g. a `null` entry).
    pub percent: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    /// As reported by the provider (RFC 3339 or a local time string); empty when absent.
    pub resets_at: String,
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

/// Maps a plugin's JSON answer onto its windows. Pure, so a new provider is just a test fixture.
pub fn readings(plugin: &Plugin, body: &Value) -> Vec<Reading> {
    plugin
        .windows
        .iter()
        .map(|w| {
            let obj = if w.path.is_empty() {
                Some(body)
            } else {
                body.pointer(&w.path)
            };
            let used = obj.and_then(|o| num(o.get(&w.used)));
            let limit = w
                .limit
                .as_deref()
                .and_then(|l| obj.and_then(|o| num(o.get(l))));
            let percent = match (used, limit) {
                (Some(u), Some(l)) if l > 0.0 => Some(u / l * 100.0),
                // no total given: the field is a percentage (Anthropic's `utilization`)
                (Some(u), _) => Some(u),
                (None, _) => None,
            };
            Reading {
                label: w.label.clone(),
                percent,
                used,
                limit,
                resets_at: w
                    .resets_at
                    .as_deref()
                    .map(|f| obj.map(|o| text(o.get(f))).unwrap_or_default())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// The account's token-set value (Secret `tok-<account>-<set>`, field `key`).
async fn token(st: &AppState, account: &str, set: &str, key: &str) -> Option<String> {
    if set.is_empty() || key.is_empty() {
        return None;
    }
    Api::<Secret>::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
        .get_opt(&crate::secrets::token_secret_name(account, set))
        .await
        .ok()
        .flatten()?
        .data?
        .get(key)
        .map(|v| String::from_utf8_lossy(&v.0).into_owned())
}

pub struct PluginView {
    pub id: String,
    pub title: String,
    pub description: String,
    pub url: String,
    /// Why the numbers are missing; empty when `windows` has data.
    pub error: String,
    pub windows: Vec<Reading>,
}

async fn fetch(st: &AppState, plugin: &Plugin, token: &str) -> Result<Value, String> {
    let mut req =
        st.0.http
            .get(&plugin.url)
            .bearer_auth(token)
            .header("accept", "application/json");
    for (k, v) in &plugin.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await.map_err(|e| {
        format!(
            "{url}: {}",
            if e.is_timeout() {
                "no answer in time (timed out)".to_string()
            } else {
                e.to_string()
            },
            url = plugin.url
        )
    })?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .map(|m| m.as_str().unwrap_or_default().to_string())
                    .or_else(|| {
                        v.get("message")
                            .map(|m| m.as_str().unwrap_or_default().into())
                    })
            })
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| text.chars().take(200).collect());
        return Err(format!("{}: {msg}", status.as_u16()));
    }
    serde_json::from_str(&text).map_err(|e| format!("unexpected answer: {e}"))
}

async fn page_handler(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let Some(a) = st.0.account_of(&user).await? else {
        return Ok(axum::response::Redirect::to("/account").into_response());
    };
    let account = a.name_any();
    let mut views = Vec::with_capacity(st.0.usage.len());
    for p in &st.0.usage {
        let mut view = PluginView {
            id: p.id.clone(),
            title: p.title.clone(),
            description: p.description.clone(),
            url: p.url.clone(),
            error: String::new(),
            windows: vec![],
        };
        if p.url.is_empty() {
            view.error = "Not configured: set the endpoint in the portal.usage values.".into();
        } else {
            match token(&st, &account, &p.token_set, &p.token_key).await {
                None => {
                    view.error = format!(
                        "No token: add a token set \"{}\" with {} on the Tokens page.",
                        p.token_set, p.token_key
                    )
                }
                Some(t) => match fetch(&st, p, &t).await {
                    Ok(body) => {
                        view.windows = readings(p, &body);
                        if view.windows.iter().all(|w| w.percent.is_none()) {
                            view.error = "The answer has no numbers for these windows.".into();
                        }
                    }
                    Err(e) => {
                        tracing::warn!(plugin = %p.id, %e, "usage request failed");
                        view.error = e;
                    }
                },
            }
        }
        views.push(view);
    }
    Ok(page(UsagePage {
        csrf: Some(user.csrf.clone()),
        user,
        plugins: views,
    })?
    .into_response())
}

#[derive(Template)]
#[template(path = "usage.html")]
struct UsagePage {
    csrf: Option<String>,
    user: Session,
    plugins: Vec<PluginView>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body() -> Value {
        serde_json::from_str(
            r#"{"five_hour": {"utilization": 42.5, "resets_at": "2026-12-13T23:00:00Z"},
                "seven_day": {"utilization": 10, "resets_at": "2026-12-20T00:00:00Z"},
                "seven_day_opus": null}"#,
        )
        .unwrap()
    }

    #[test]
    fn builtin_plugins_parse() {
        let p = defaults();
        assert_eq!(p[0].id, "claude-code");
        assert_eq!(p[0].token_key, "CLAUDE_CODE_OAUTH_TOKEN");
        assert_eq!(p[0].windows.len(), 3);
        assert!(p.iter().any(|p| p.id == "opencode-go"));
        assert!(
            p.iter()
                .find(|p| p.id == "opencode-go")
                .unwrap()
                .url
                .is_empty()
        );
    }

    #[test]
    fn maps_an_answer_onto_windows() {
        let p = defaults().remove(0);
        let r = readings(&p, &body());
        assert_eq!(r[0].label, "5 hours");
        assert_eq!(r[0].percent, Some(42.5));
        assert_eq!(r[0].resets_at, "2026-12-13T23:00:00Z");
        assert_eq!(r[1].percent, Some(10.0));
        // a `null` window is shown without numbers, not as an error
        assert_eq!(r[2].percent, None);
        assert_eq!(r[2].label, "7 days (Opus)");
    }

    #[test]
    fn used_over_limit() {
        let p = Plugin {
            id: "x".into(),
            title: "X".into(),
            description: String::new(),
            token_set: String::new(),
            token_key: String::new(),
            url: "https://x".into(),
            headers: BTreeMap::new(),
            windows: vec![Window {
                label: "tokens".into(),
                path: "/usage".into(),
                used: "used".into(),
                limit: Some("limit".into()),
                resets_at: None,
            }],
        };
        let b: Value = serde_json::from_str(r#"{"usage": {"used": 25, "limit": 200}}"#).unwrap();
        let r = readings(&p, &b);
        assert_eq!(r[0].percent, Some(12.5));
        assert_eq!((r[0].used, r[0].limit), (Some(25.0), Some(200.0)));
        assert_eq!(r[0].resets_at, "");
    }

    #[test]
    fn a_plugin_file_replaces_the_defaults() {
        let p = parse("plugins:\n  - {id: a, title: A, url: 'https://a', windows: []}\n").unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].id, "a");
        assert_eq!(p[0].token_set, "");
        assert!(parse("plugins: [{").is_err());
    }
}
