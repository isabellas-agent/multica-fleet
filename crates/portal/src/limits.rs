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
//! The requests, the Messages API fallback for Anthropic's strict usage endpoint
//! (`FLEET_PORTAL_CLAUDE_PROBE_MODEL`, a Haiku by default) and the per-credential cache live in the
//! `plan-limits` crate, shared with `fleet-agent`.
//!
//! Answers are cached per credential for [`TTL`]; a failed request keeps showing the last good
//! windows (marked stale). Each subscription is therefore shown once, also when no machine runs.
//! `FLEET_PORTAL_CLAUDE_LIMITS_URL` / `FLEET_PORTAL_CLAUDE_PROBE_URL` /
//! `FLEET_PORTAL_OPENCODE_GO_URL` override the endpoints (`off` disables one).

use std::sync::OnceLock;
use std::time::Duration;

use plan_limits::{Checker, Endpoints, Kind, key_hint};
use serde_json::Value;

use crate::subscriptions::{CLAUDE_TOKEN_VAR, Subscription};
use crate::usage::LimitGroup;

/// How long one answer is reused.
pub const TTL: Duration = Duration::from_secs(300);
/// A manual refresh asks again only for answers at least this old: clicking the button over and
/// over must not hammer the providers (Anthropic rate-limits its usage endpoint).
pub const MIN_REFRESH: Duration = Duration::from_secs(30);
/// How often the background trigger may spend a Claude Messages API probe for a `setup-token`
/// credential whose usage endpoint refuses it.
pub const TRIGGER_PROBE_TTL: Duration = Duration::from_secs(30 * 60);

pub const CLAUDE_LABEL: &str = "Plan limits";
pub const GO_LABEL: &str = "OpenCode Go";

/// The credentials of a subscription that have limits to ask for.
pub fn credentials(sub: &Subscription, now: f64) -> Vec<(Kind, String)> {
    let mut out = vec![];
    for var in [CLAUDE_TOKEN_VAR, "ANTHROPIC_OAUTH_TOKEN"] {
        if let Some(t) = sub.vars.get(var).filter(|t| !t.trim().is_empty()) {
            out.push((Kind::Claude, t.trim().to_string()));
        }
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

fn checker() -> &'static Checker {
    static C: OnceLock<Checker> = OnceLock::new();
    C.get_or_init(Checker::new)
}

/// Separate cache for the background fallback trigger, with the paid Messages API probe disabled.
fn trigger_checker() -> &'static Checker {
    static C: OnceLock<Checker> = OnceLock::new();
    C.get_or_init(Checker::new)
}

/// Long-lived cache of the trigger's Messages API fallback for setup-token credentials.
fn trigger_probe_checker() -> &'static Checker {
    static C: OnceLock<Checker> = OnceLock::new();
    C.get_or_init(Checker::new)
}

pub fn endpoints(cfg: &api::Config) -> Endpoints {
    Endpoints {
        claude_usage_url: cfg.portal_claude_limits_url.clone(),
        claude_probe_url: cfg.portal_claude_probe_url.clone(),
        claude_probe_model: cfg.portal_claude_probe_model.clone(),
        go_url: cfg.portal_opencode_go_url.clone(),
        user_agent: "multica-fleet-portal".into(),
    }
}

/// Drops cached trigger answers for credentials no longer present in the account set.
pub fn retain_trigger(keep: &[(plan_limits::Kind, String)]) {
    trigger_checker().retain(keep);
    trigger_probe_checker().retain(keep);
}

/// The limit groups of one subscription (answers are cached for [`TTL`]; `refresh` accepts only
/// answers younger than [`MIN_REFRESH`]): `(label, group)` per credential with limits.
pub async fn of_subscription(
    http: &reqwest::Client,
    cfg: &api::Config,
    sub: &Subscription,
    refresh: bool,
) -> Vec<(&'static str, LimitGroup)> {
    let ep = endpoints(cfg);
    of_subscription_with(http, &ep, sub, refresh, checker(), None).await
}

/// Background-trigger variant. It normally avoids the paid Claude Messages API probe, but a
/// `claude setup-token` credential's usage endpoint refuses it (`403 NO_SCOPE`); for those the
/// trigger falls back to a throttled probe (cached up to [`TRIGGER_PROBE_TTL`]).
pub async fn of_subscription_for_trigger(
    http: &reqwest::Client,
    cfg: &api::Config,
    sub: &Subscription,
    refresh: bool,
) -> Vec<(&'static str, LimitGroup)> {
    let mut ep = endpoints(cfg);
    let probe_ep = endpoints(cfg);
    ep.claude_probe_url = "off".into();
    of_subscription_with(
        http,
        &ep,
        sub,
        refresh,
        trigger_checker(),
        Some((&probe_ep, trigger_probe_checker(), TRIGGER_PROBE_TTL)),
    )
    .await
}

async fn of_subscription_with(
    http: &reqwest::Client,
    ep: &Endpoints,
    sub: &Subscription,
    refresh: bool,
    checker: &Checker,
    probe_fallback: Option<(&Endpoints, &Checker, Duration)>,
) -> Vec<(&'static str, LimitGroup)> {
    let max_age = if refresh { MIN_REFRESH } else { TTL };
    let mut out = vec![];
    for (kind, cred) in credentials(sub, plan_limits::now_secs()) {
        let probe_enabled = probe_fallback.is_some_and(|(probe_ep, _, _)| {
            kind == Kind::Claude && probe_ep.claude_probe_url != "off"
        });
        if !ep.enabled(kind) && !probe_enabled {
            continue;
        }
        let mut checked = checker.check(http, ep, kind, &cred, max_age).await;
        let needs_probe = kind == Kind::Claude
            && checked.last_good.is_none()
            && match &checked.result {
                // A revoked token fails the probe too and is not a plan-limit answer.
                Err(e) => e != "token expired or revoked",
                Ok(w) => w.is_empty(),
            };
        if needs_probe
            && let Some((probe_ep, probe_checker, max_age)) = probe_fallback
            && probe_ep.claude_probe_url != "off"
        {
            checked = probe_checker
                .check(http, probe_ep, kind, &cred, max_age)
                .await;
        }
        // a long-lived `claude setup-token` token has no profile scope and a Zen key is not a Go
        // login: a property of the credential, not an error to show (the usage page notes it) —
        // with the Messages API fallback on, the setup-token still gets its windows from there
        if checked.nothing_to_show() {
            continue;
        }
        let (label, key_hint) = match kind {
            Kind::Claude => (CLAUDE_LABEL, String::new()),
            Kind::Go => (GO_LABEL, key_hint(&cred)),
        };
        out.push((
            label,
            LimitGroup {
                key_hint,
                ..checked.group()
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

    #[tokio::test]
    async fn setup_token_trigger_uses_throttled_messages_probe() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/usage"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/messages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("anthropic-ratelimit-unified-5h-utilization", "1.0")
                    .insert_header("anthropic-ratelimit-unified-5h-reset", "1797364800")
                    .insert_header("anthropic-ratelimit-unified-5h-status", "rejected"),
            )
            .mount(&server)
            .await;
        let ep = Endpoints {
            claude_usage_url: format!("{}/usage", server.uri()),
            claude_probe_url: format!("{}/messages", server.uri()),
            claude_probe_model: "claude-haiku-5-5".into(),
            go_url: "off".into(),
            user_agent: "test".into(),
        };
        let mut no_probe = ep.clone();
        no_probe.claude_probe_url = "off".into();
        let sub = sub(&[(CLAUDE_TOKEN_VAR, "sk-ant-oat01-token")]);
        let groups = of_subscription_with(
            &reqwest::Client::new(),
            &no_probe,
            &sub,
            true,
            &Checker::new(),
            Some((&ep, &Checker::new(), TRIGGER_PROBE_TTL)),
        )
        .await;
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, CLAUDE_LABEL);
        assert!(
            groups[0]
                .1
                .windows
                .iter()
                .any(|w| w.status == "rate-limited" && w.percent >= 100.0),
            "{:?}",
            groups[0].1
        );
    }
}
