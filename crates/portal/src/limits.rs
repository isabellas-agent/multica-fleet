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
//! Answers are cached per credential for [`TTL`]; a failed request keeps showing the last good
//! windows (marked stale). Each subscription is therefore shown once, also when no machine runs.
//! `FLEET_PORTAL_CLAUDE_LIMITS_URL` / `FLEET_PORTAL_OPENCODE_GO_URL` override the endpoints
//! (`off` disables one).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::subscriptions::{CLAUDE_TOKEN_VAR, Subscription};
use crate::usage::{LimitGroup, Window};

/// How long one answer is reused.
pub const TTL: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(8);

pub const CLAUDE_LABEL: &str = "Plan limits";
pub const GO_LABEL: &str = "OpenCode Go";

const CLAUDE_WINDOWS: &[(&str, &str)] = &[
    ("five_hour", "5 hours"),
    ("seven_day", "Week"),
    ("seven_day_opus", "Week · Opus"),
    ("seven_day_sonnet", "Week · Sonnet"),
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

async fn fetch(
    http: &reqwest::Client,
    url: &str,
    kind: Kind,
    cred: &str,
) -> Result<Vec<Window>, String> {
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
        "provider not reachable".to_string()
    })?;
    let status = r.status().as_u16();
    if !r.status().is_success() {
        return Err(match (kind, status) {
            (Kind::Claude, 401) => "token expired or revoked".into(),
            (Kind::Claude, 403) => {
                "this token cannot read plan limits (a `claude setup-token` token usually cannot)"
                    .into()
            }
            (Kind::Claude, 429) => "rate limited by Anthropic · retrying later".into(),
            (Kind::Go, 401) => "key rejected or missing the usage:read permission".into(),
            (Kind::Go, 403) => "no OpenCode Go subscription for this key".into(),
            _ => format!("HTTP {status}"),
        });
    }
    let payload: Value = r
        .json()
        .await
        .map_err(|_| "unexpected response".to_string())?;
    let w = windows(&payload, kind);
    if w.is_empty() {
        return Err("unexpected response".into());
    }
    Ok(w)
}

/// The limit groups of one subscription: `(label, group)` per credential with limits.
pub async fn of_subscription(
    http: &reqwest::Client,
    cfg: &api::Config,
    sub: &Subscription,
) -> Vec<(&'static str, LimitGroup)> {
    let now = now_secs();
    let mut out = vec![];
    for (kind, cred) in credentials(sub, now) {
        let (url, label) = match kind {
            Kind::Claude => (&cfg.portal_claude_limits_url, CLAUDE_LABEL),
            Kind::Go => (&cfg.portal_opencode_go_url, GO_LABEL),
        };
        if url == "off" {
            continue;
        }
        let key = (kind, cred.clone());
        let fresh = {
            let c = cache().lock().expect("limits cache");
            c.get(&key)
                .filter(|e| e.at.elapsed() < TTL)
                .map(|e| (e.result.clone(), e.last_good.clone(), e.checked_at))
        };
        let (result, last_good, checked_at) = match fresh {
            Some(f) => f,
            None => {
                let result = fetch(http, url, kind, &cred).await;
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
        // plan limits, so that is a property of the token, not an error to show (the usage
        // page notes it instead)
        if kind == Kind::Claude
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
}
