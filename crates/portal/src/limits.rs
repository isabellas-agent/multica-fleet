//! Plan limits of subscriptions, asked by the portal itself (HOME-25).
//!
//! A subscription's limits depend only on its credential, not on a machine: the portal holds the
//! credential (the agent profiles Secret), so it asks the provider directly — the same
//! (undocumented) endpoints the machine image's collectors use (`agents_info.py`):
//!
//! - Claude: `GET https://api.anthropic.com/api/oauth/usage` with the OAuth access token
//!   (`CLAUDE_CODE_OAUTH_TOKEN`, or the `anthropic` OAuth login in a Pi/Oh My Pi login file while
//!   its access token is valid — never refreshed here, that would rotate the CLI's refresh token);
//! - OpenCode Go: `GET https://opencode.ai/zen/go/v1/usage` with the key (`OPENCODE_API_KEY`, or the
//!   `opencode-go` entry of a Pi/Oh My Pi login file).
//!
//! Anthropic's usage endpoint is strict: it answers 429 for long stretches, and 403 for a
//! `claude setup-token` token (no profile scope). Then the portal falls back to the Messages API:
//! a 1-token request (`FLEET_PORTAL_CLAUDE_PROBE_MODEL`, a Haiku by default) whose
//! `anthropic-ratelimit-unified-{5h,7d}-{utilization,reset,status}` response headers carry the same
//! windows — the source Claude Code itself shows its limits from. The usage endpoint is then left
//! alone for its `Retry-After` (429) or [`SCOPE_BACKOFF`] (403).
//!
//! Answers are cached per credential for [`TTL`]; a failed request keeps showing the last good
//! windows (marked stale). Each subscription is therefore shown once, also when no machine runs.
//! `FLEET_PORTAL_CLAUDE_LIMITS_URL` / `FLEET_PORTAL_CLAUDE_PROBE_URL` /
//! `FLEET_PORTAL_OPENCODE_GO_URL` override the endpoints (`off` disables one).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::subscriptions::{CLAUDE_TOKEN_VAR, Subscription};
use crate::usage::{LimitGroup, Window};

/// How long one answer is reused.
pub const TTL: Duration = Duration::from_secs(300);
/// A manual refresh asks again only for answers at least this old: clicking the button over and
/// over must not hammer the providers (Anthropic rate-limits its usage endpoint).
pub const MIN_REFRESH: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(8);
/// How long the usage endpoint is skipped after a 429 without `Retry-After`.
const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(900);
/// How long the usage endpoint is skipped for a token it refused (403: missing scope).
const SCOPE_BACKOFF: Duration = Duration::from_secs(6 * 3600);
/// Claude Code's identity line: subscription OAuth tokens are accepted on the Messages API only
/// with it as the system prompt.
const CLAUDE_CODE_SYSTEM: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

pub const CLAUDE_LABEL: &str = "Plan limits";
pub const GO_LABEL: &str = "OpenCode Go";

const CLAUDE_WINDOWS: &[(&str, &str)] = &[
    ("five_hour", "5 hours"),
    ("seven_day", "Week"),
    ("seven_day_opus", "Week · Opus"),
    ("seven_day_sonnet", "Week · Sonnet"),
];
/// `anthropic-ratelimit-unified-<claim>-*` response headers → window id and label.
const CLAUDE_HEADER_WINDOWS: &[(&str, &str, &str)] = &[
    ("5h", "five_hour", "5 hours"),
    ("7d", "seven_day", "Week"),
    ("7d_opus", "seven_day_opus", "Week · Opus"),
    ("7d_sonnet", "seven_day_sonnet", "Week · Sonnet"),
];
const GO_WINDOWS: &[(&str, &str)] = &[
    ("rolling", "5 hours"),
    ("weekly", "Week"),
    ("monthly", "Month"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Claude,
    Go,
}

/// The credentials of a subscription that have limits to ask for.
pub fn credentials(sub: &Subscription, now: f64) -> Vec<(Kind, String)> {
    let mut out = vec![];
    if let Some(t) = sub
        .vars
        .get(CLAUDE_TOKEN_VAR)
        .filter(|t| !t.trim().is_empty())
    {
        out.push((Kind::Claude, t.trim().to_string()));
    }
    if let Some(k) = sub
        .vars
        .get("OPENCODE_API_KEY")
        .filter(|k| !k.trim().is_empty())
    {
        out.push((Kind::Go, k.trim().to_string()));
    }
    for var in ["PI_AUTH_JSON", "OMP_AUTH_JSON"] {
        let Some(file) = sub
            .vars
            .get(var)
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
        else {
            continue;
        };
        if let Some(k) = file["opencode-go"]["key"]
            .as_str()
            .filter(|k| !k.is_empty())
        {
            out.push((Kind::Go, k.to_string()));
        }
        let a = &file["anthropic"];
        let expires = a["expires"]
            .as_f64()
            .map(|e| if e > 1e12 { e / 1000.0 } else { e });
        if a["type"] == "oauth"
            && let Some(t) = a["access"].as_str().filter(|t| !t.is_empty())
            && expires.is_none_or(|e| e > now)
        {
            out.push((Kind::Claude, t.to_string()));
        }
    }
    let mut seen = Vec::new();
    out.retain(|item| {
        if seen.contains(item) {
            false
        } else {
            seen.push(item.clone());
            true
        }
    });
    out
}

/// Last four characters of a Go key for display (char-safe for non-ASCII login files).
fn key_hint(cred: &str) -> String {
    if cred.chars().count() <= 8 {
        return String::new();
    }
    let tail: String = cred
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

struct Cached {
    at: Instant,
    checked_at: f64,
    result: Result<Vec<Window>, String>,
    last_good: Option<(Vec<Window>, f64)>,
}

fn cache() -> &'static Mutex<HashMap<(Kind, String), Cached>> {
    static C: OnceLock<Mutex<HashMap<(Kind, String), Cached>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default()
}

/// RFC 3339 / ISO timestamp → seconds.
fn parse_time(v: &Value) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        return Some(if n > 1e12 { n / 1000.0 } else { n });
    }
    let s = v.as_str()?;
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp_nanos() as f64 / 1e9)
}

fn windows(payload: &Value, kind: Kind) -> Vec<Window> {
    let (root, spec, pct, reset) = match kind {
        Kind::Claude => (payload, CLAUDE_WINDOWS, "utilization", "resets_at"),
        Kind::Go => (&payload["usage"], GO_WINDOWS, "percent", "resetsAt"),
    };
    spec.iter()
        .filter_map(|(id, label)| {
            let e = &root[*id];
            let percent = e[pct].as_f64()?.clamp(0.0, 100.0);
            Some(Window {
                id: id.to_string(),
                label: label.to_string(),
                percent,
                status: match kind {
                    Kind::Claude if percent >= 100.0 => "rate-limited".into(),
                    Kind::Claude => "ok".into(),
                    Kind::Go => e["status"].as_str().unwrap_or_default().to_string(),
                },
                resets_at: parse_time(&e[reset]),
            })
        })
        .collect()
}

/// A failed request: the message to show, the HTTP status and its `Retry-After`.
#[derive(Debug)]
struct Failure {
    message: String,
    status: Option<u16>,
    retry_after: Option<Duration>,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Failure {
            message: message.into(),
            status: None,
            retry_after: None,
        }
    }
}

fn retry_after(h: &reqwest::header::HeaderMap) -> Option<Duration> {
    h.get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

async fn fetch(
    http: &reqwest::Client,
    url: &str,
    kind: Kind,
    cred: &str,
) -> Result<Vec<Window>, Failure> {
    let mut req = http
        .get(url)
        .bearer_auth(cred)
        .header("Accept", "application/json")
        .header("User-Agent", "multica-fleet-portal")
        .timeout(TIMEOUT);
    if kind == Kind::Claude {
        req = req.header("anthropic-beta", "oauth-2025-04-20");
    }
    let r = req.send().await.map_err(|e| {
        tracing::debug!(error = %e, "subscription limits request");
        Failure::new("provider not reachable")
    })?;
    let status = r.status().as_u16();
    if !r.status().is_success() {
        return Err(Failure {
            message: match (kind, status) {
                (Kind::Claude, 401) => "token expired or revoked".into(),
                (Kind::Claude, 403) => {
                    "this token cannot read plan limits (a `claude setup-token` token usually cannot)"
                        .into()
                }
                (Kind::Claude, 429) => "rate limited by Anthropic · retrying later".into(),
                (Kind::Go, 401) => "key rejected or missing the usage:read permission".into(),
                (Kind::Go, 403) => "no OpenCode Go subscription for this key".into(),
                _ => format!("HTTP {status}"),
            },
            status: Some(status),
            retry_after: retry_after(r.headers()),
        });
    }
    let payload: Value = r
        .json()
        .await
        .map_err(|_| Failure::new("unexpected response"))?;
    let w = windows(&payload, kind);
    if w.is_empty() {
        return Err(Failure::new("unexpected response"));
    }
    Ok(w)
}

/// The Claude windows in Messages API response headers (`anthropic-ratelimit-unified-*`;
/// utilization is a fraction, reset a Unix time).
fn header_windows(h: &reqwest::header::HeaderMap) -> Vec<Window> {
    let get = |claim: &str, field: &str| {
        h.get(format!("anthropic-ratelimit-unified-{claim}-{field}"))
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    CLAUDE_HEADER_WINDOWS
        .iter()
        .filter_map(|(claim, id, label)| {
            let fraction: f64 = get(claim, "utilization")?.parse().ok()?;
            let percent = (fraction * 100.0).clamp(0.0, 100.0);
            let rejected = get(claim, "status") == Some("rejected");
            Some(Window {
                id: id.to_string(),
                label: label.to_string(),
                percent,
                status: if rejected || percent >= 100.0 {
                    "rate-limited".into()
                } else {
                    "ok".into()
                },
                resets_at: get(claim, "reset").and_then(|v| {
                    parse_time(&match v.parse::<f64>() {
                        Ok(n) => Value::from(n),
                        Err(_) => Value::from(v),
                    })
                }),
            })
        })
        .collect()
}

/// The Messages API fallback: one 1-token request, windows from its rate-limit headers (also on
/// a 429 — an exhausted subscription still reports them).
async fn probe(
    http: &reqwest::Client,
    url: &str,
    model: &str,
    cred: &str,
) -> Result<Vec<Window>, Failure> {
    let body = serde_json::json!({
        "model": model,
        "max_tokens": 1,
        "system": CLAUDE_CODE_SYSTEM,
        "messages": [{"role": "user", "content": "."}],
    });
    let r = http
        .post(url)
        .bearer_auth(cred)
        .header("Accept", "application/json")
        .header("User-Agent", "multica-fleet-portal")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "oauth-2025-04-20")
        .json(&body)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            tracing::debug!(error = %e, "claude rate-limit probe");
            Failure::new("provider not reachable")
        })?;
    let w = header_windows(r.headers());
    if !w.is_empty() {
        return Ok(w);
    }
    let status = r.status().as_u16();
    Err(Failure {
        message: match status {
            401 => "token expired or revoked".into(),
            429 => "rate limited by Anthropic · retrying later".into(),
            _ if r.status().is_success() => "no rate-limit headers in the answer".into(),
            s => format!("Messages API: HTTP {s}"),
        },
        status: Some(status),
        retry_after: None,
    })
}

/// Usage endpoints skipped per Claude credential: until when, and the message it gave.
fn usage_backoff() -> &'static Mutex<HashMap<String, (Instant, String)>> {
    static B: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    B.get_or_init(Default::default)
}

/// Claude plan limits: the usage endpoint, else (429, 403, …) the Messages API headers.
async fn fetch_claude(
    http: &reqwest::Client,
    cfg: &api::Config,
    cred: &str,
) -> Result<Vec<Window>, String> {
    let usage_url = cfg.portal_claude_limits_url.as_str();
    let probe_url = cfg.portal_claude_probe_url.as_str();
    let skipped = {
        let mut b = usage_backoff().lock().expect("usage backoff");
        match b.get(cred) {
            Some((until, msg)) if *until > Instant::now() => Some(msg.clone()),
            Some(_) => {
                b.remove(cred);
                None
            }
            None => None,
        }
    };
    let usage_err = match skipped {
        Some(msg) => msg,
        None if usage_url == "off" => String::new(),
        None => match fetch(http, usage_url, Kind::Claude, cred).await {
            Ok(w) => return Ok(w),
            // a revoked token fails on the Messages API as well
            Err(f) if f.status == Some(401) => return Err(f.message),
            Err(f) => {
                let backoff = match f.status {
                    Some(429) => Some(
                        f.retry_after
                            .unwrap_or(RATE_LIMIT_BACKOFF)
                            .clamp(Duration::from_secs(60), SCOPE_BACKOFF),
                    ),
                    Some(403) => Some(SCOPE_BACKOFF),
                    _ => None,
                };
                if let Some(d) = backoff {
                    usage_backoff()
                        .lock()
                        .expect("usage backoff")
                        .insert(cred.to_string(), (Instant::now() + d, f.message.clone()));
                }
                f.message
            }
        },
    };
    if probe_url == "off" {
        return Err(if usage_err.is_empty() {
            "unexpected response".into()
        } else {
            usage_err
        });
    }
    probe(http, probe_url, &cfg.portal_claude_probe_model, cred)
        .await
        .map_err(|f| f.message)
}

/// The limit groups of one subscription (answers are cached for [`TTL`]; `refresh` accepts only
/// answers younger than [`MIN_REFRESH`]): `(label, group)` per credential with limits.
pub async fn of_subscription(
    http: &reqwest::Client,
    cfg: &api::Config,
    sub: &Subscription,
    refresh: bool,
) -> Vec<(&'static str, LimitGroup)> {
    let now = now_secs();
    let max_age = if refresh { MIN_REFRESH } else { TTL };
    let mut out = vec![];
    for (kind, cred) in credentials(sub, now) {
        let enabled = match kind {
            Kind::Claude => {
                cfg.portal_claude_limits_url != "off" || cfg.portal_claude_probe_url != "off"
            }
            Kind::Go => cfg.portal_opencode_go_url != "off",
        };
        if !enabled {
            continue;
        }
        let label = match kind {
            Kind::Claude => CLAUDE_LABEL,
            Kind::Go => GO_LABEL,
        };
        let key = (kind, cred.clone());
        let fresh = {
            let c = cache().lock().expect("limits cache");
            c.get(&key)
                .filter(|e| e.at.elapsed() < max_age)
                .map(|e| (e.result.clone(), e.last_good.clone(), e.checked_at))
        };
        let (result, last_good, checked_at) = match fresh {
            Some(f) => f,
            None => {
                let result = match kind {
                    Kind::Claude => fetch_claude(http, cfg, &cred).await,
                    Kind::Go => fetch(http, &cfg.portal_opencode_go_url, kind, &cred)
                        .await
                        .map_err(|f| f.message),
                };
                let mut c = cache().lock().expect("limits cache");
                let prev = c.get(&key).and_then(|e| e.last_good.clone());
                let last_good = match &result {
                    Ok(w) => Some((w.clone(), now)),
                    Err(_) => prev,
                };
                c.insert(
                    key,
                    Cached {
                        at: Instant::now(),
                        checked_at: now,
                        result: result.clone(),
                        last_good: last_good.clone(),
                    },
                );
                (result, last_good, now)
            }
        };
        // a long-lived `claude setup-token` token has no profile scope: it never can read the
        // plan limits from the usage endpoint, so that is a property of the token, not an error
        // to show (the usage page notes it instead) — unless the Messages API fallback is on
        if kind == Kind::Claude
            && cfg.portal_claude_probe_url == "off"
            && result
                .as_ref()
                .is_err_and(|e| e.starts_with("this token cannot"))
            && last_good.is_none()
        {
            continue;
        }
        // a Zen key is not a Go login: nothing to show
        if kind == Kind::Go
            && result
                .as_ref()
                .is_err_and(|e| e.starts_with("no OpenCode Go"))
            && last_good.is_none()
        {
            continue;
        }
        let key_hint = if kind == Kind::Go {
            key_hint(&cred)
        } else {
            String::new()
        };
        out.push((
            label,
            LimitGroup {
                key_hint,
                checked_at: Some(checked_at),
                stale: result.is_err() && last_good.is_some(),
                error: result.as_ref().err().cloned(),
                windows: last_good
                    .as_ref()
                    .map(|(w, _)| w.clone())
                    .unwrap_or_default(),
                windows_checked_at: last_good.as_ref().map(|(_, t)| *t),
                ..Default::default()
            },
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sub(vars: &[(&str, &str)]) -> Subscription {
        Subscription {
            name: "s".into(),
            harness: "pi".into(),
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            ..Default::default()
        }
    }

    #[test]
    fn key_hints_are_char_safe() {
        assert_eq!(key_hint("short"), "");
        assert_eq!(key_hint("sk-abcdefgh"), "…efgh");
        assert_eq!(key_hint("sk-αβγδεζη"), "…δεζη");
    }

    #[test]
    fn credentials_of_tokens_and_login_files() {
        assert_eq!(
            credentials(
                &sub(&[(CLAUDE_TOKEN_VAR, " sk-ant-x "), ("OPENCODE_API_KEY", "k1")]),
                0.0
            ),
            [(Kind::Claude, "sk-ant-x".into()), (Kind::Go, "k1".into())]
        );
        let file = r#"{"opencode-go": {"type": "api_key", "key": "go-1"},
                       "anthropic": {"type": "oauth", "access": "acc", "refresh": "r", "expires": 2000000}}"#;
        assert_eq!(
            credentials(&sub(&[("PI_AUTH_JSON", file)]), 1000.0),
            [(Kind::Go, "go-1".into()), (Kind::Claude, "acc".into())]
        );
        // an expired access token is not used (refreshing it would log the CLI out)
        assert_eq!(
            credentials(&sub(&[("PI_AUTH_JSON", file)]), 3_000_000.0),
            [(Kind::Go, "go-1".into())]
        );
        assert!(
            credentials(&sub(&[("OTHER", "x"), ("OMP_AUTH_JSON", "not json")]), 0.0).is_empty()
        );
    }

    #[test]
    fn windows_of_both_providers() {
        let c = serde_json::json!({"five_hour": {"utilization": 42.5, "resets_at": "2026-12-15T20:00:00Z"},
                                   "seven_day": {"utilization": 100}, "seven_day_opus": null});
        let w = windows(&c, Kind::Claude);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].label, "5 hours");
        assert_eq!(w[0].resets_at, Some(1797364800.0));
        assert_eq!(w[1].status, "rate-limited");
        let g = serde_json::json!({"usage": {"rolling": {"percent": 3, "status": "ok", "resetsAt": 1797364800000u64}}});
        let w = windows(&g, Kind::Go);
        assert_eq!(
            (w[0].label.as_str(), w[0].resets_at),
            ("5 hours", Some(1797364800.0))
        );
    }

    fn cfg(server: &str, usage: bool) -> api::Config {
        let usage_url = if usage {
            format!("{server}/api/oauth/usage")
        } else {
            "off".into()
        };
        let probe_url = format!("{server}/v1/messages");
        api::Config::from_vars([
            ("FLEET_MULTICA_SERVER_URL", "http://multica.test"),
            ("FLEET_PORTAL_CLAUDE_LIMITS_URL", usage_url.as_str()),
            ("FLEET_PORTAL_CLAUDE_PROBE_URL", probe_url.as_str()),
        ])
        .unwrap()
    }

    fn probe_answer(status: u16) -> wiremock::ResponseTemplate {
        wiremock::ResponseTemplate::new(status)
            .insert_header("anthropic-ratelimit-unified-status", "allowed")
            .insert_header("anthropic-ratelimit-unified-5h-utilization", "0.37")
            .insert_header("anthropic-ratelimit-unified-5h-reset", "1797364800")
            .insert_header("anthropic-ratelimit-unified-5h-status", "allowed")
            .insert_header("anthropic-ratelimit-unified-7d-utilization", "1.0")
            .insert_header("anthropic-ratelimit-unified-7d-reset", "1797796800")
            .insert_header("anthropic-ratelimit-unified-7d-status", "rejected")
    }

    #[test]
    fn windows_from_rate_limit_headers() {
        let mut h = reqwest::header::HeaderMap::new();
        for (k, v) in [
            ("anthropic-ratelimit-unified-5h-utilization", "0.425"),
            ("anthropic-ratelimit-unified-5h-reset", "1797364800"),
            ("anthropic-ratelimit-unified-7d-utilization", "0.9"),
            (
                "anthropic-ratelimit-unified-7d-reset",
                "2026-12-15T20:00:00Z",
            ),
            ("anthropic-ratelimit-unified-7d-status", "allowed_warning"),
            ("anthropic-ratelimit-unified-7d_opus-utilization", "x"),
        ] {
            h.insert(k, v.parse().unwrap());
        }
        let w = header_windows(&h);
        assert_eq!(w.len(), 2);
        assert_eq!(
            (w[0].id.as_str(), w[0].label.as_str(), w[0].resets_at),
            ("five_hour", "5 hours", Some(1797364800.0))
        );
        assert!((w[0].percent - 42.5).abs() < 1e-9);
        assert_eq!(
            (w[1].label.as_str(), w[1].status.as_str(), w[1].resets_at),
            ("Week", "ok", Some(1797364800.0))
        );
        assert!(header_windows(&reqwest::header::HeaderMap::new()).is_empty());
    }

    #[tokio::test]
    async fn rate_limited_usage_endpoint_falls_back_to_headers_and_backs_off() {
        use wiremock::matchers::{body_partial_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/oauth/usage"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("authorization", "Bearer tok-429"))
            .and(header("anthropic-beta", "oauth-2025-04-20"))
            .and(body_partial_json(
                serde_json::json!({"model": "claude-haiku-5-5", "max_tokens": 1}),
            ))
            .respond_with(probe_answer(200))
            .expect(2)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let cfg = cfg(&server.uri(), true);
        let w = fetch_claude(&http, &cfg, "tok-429").await.unwrap();
        assert_eq!(w.len(), 2);
        assert!((w[0].percent - 37.0).abs() < 1e-9);
        assert_eq!(w[0].resets_at, Some(1797364800.0));
        assert_eq!(
            (w[1].percent, w[1].status.as_str()),
            (100.0, "rate-limited")
        );
        // within Retry-After the usage endpoint is not asked again (expect(1) above)
        assert_eq!(fetch_claude(&http, &cfg, "tok-429").await.unwrap(), w);
    }

    #[tokio::test]
    async fn probe_reads_headers_of_a_429_and_reports_errors() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("authorization", "Bearer tok-full"))
            .respond_with(probe_answer(429))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("authorization", "Bearer tok-bad"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let cfg = cfg(&server.uri(), false);
        assert_eq!(
            fetch_claude(&http, &cfg, "tok-full").await.unwrap().len(),
            2
        );
        assert_eq!(
            fetch_claude(&http, &cfg, "tok-bad").await.unwrap_err(),
            "token expired or revoked"
        );
    }
}
