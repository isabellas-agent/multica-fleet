//! Usage (`/usage`): how much of each plan's limit windows is used and when they reset — Claude
//! 5 hours and week, OpenCode Go 5 hours, week and month. Nothing else: token counts of the
//! harnesses are not shown (HOME-51).
//!
//! Subscriptions (`crate::subscriptions`) come first: the plan limits of each configured
//! subscription are shown once, asked by the portal itself with the subscription's credential
//! (`crate::limits`), so they show without a running machine. Only when the portal cannot answer
//! for a subscription, the first machine that reports it (`fleet-agent` labels profile tokens
//! `agent profile sub_<id>`) is used. The machine sections below show only what is not a
//! subscription: the CLI logins found on the machine (`fleet-agent` `GET /v1/usage`, which asks
//! the providers with the same `plan-limits` crate). A machine without own logins is left out.
//!
//! The page itself renders at once; its content (`/usage/data`) is loaded with a spinner, since
//! asking every machine can take seconds.
//!
//! Adding another provider is a collector in `plan-limits` + `fleet-agent` and a section here.

use askama::Template;
use axum::Router;
use axum::extract::{Query, State};
use axum::response::Html;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use futures_util::future::join_all;
use kube::api::ListParams;
use kube::{Api, ResourceExt};
use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;

use api::{Account, Machine};

use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/usage", get(shell))
        .route("/usage/data", get(data))
}

// ------------------------------------------------------------------ wire shapes

pub use plan_limits::{LimitGroup, Window};

/// A collector that may have failed as a whole (`{"error": "..."}`) instead of returning a list.
pub fn parse_list<T: serde::de::DeserializeOwned>(v: Option<&Value>) -> (Vec<T>, Option<String>) {
    match v {
        None | Some(Value::Null) => (vec![], None),
        Some(Value::Array(items)) => (
            items
                .iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect(),
            None,
        ),
        Some(Value::Object(o)) => (
            vec![],
            Some(
                o.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unexpected answer")
                    .to_string(),
            ),
        ),
        Some(other) => (vec![], Some(format!("unexpected answer: {other}"))),
    }
}

// ------------------------------------------------------------------ formatting

/// `2d 4h`, `3h 20m`, `45m`, `30s`.
pub fn duration(seconds: f64) -> String {
    let s = seconds.max(0.0) as i64;
    if s >= 86400 {
        format!("{}d {}h", s / 86400, (s % 86400) / 3600)
    } else if s >= 3600 {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

/// `2026-12-14 17:00 UTC`.
pub fn fmt_time(epoch: f64) -> String {
    match OffsetDateTime::from_unix_timestamp(epoch.round() as i64) {
        Ok(d) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02} UTC",
            d.year(),
            d.month() as u8,
            d.day(),
            d.hour(),
            d.minute()
        ),
        Err(_) => String::new(),
    }
}

// ------------------------------------------------------------------ views

pub struct WindowView {
    pub label: String,
    pub percent: f64,
    pub percent_text: String,
    pub hint: String,
    /// `full` (rate limited), `high` (≥ 80 %), empty otherwise.
    pub level: &'static str,
}

pub struct GroupView {
    pub via: String,
    pub note: String,
    pub is_error: bool,
    pub windows: Vec<WindowView>,
}

pub struct MachineUsage {
    pub machine: String,
    pub display_name: String,
    pub note: Option<String>,
    pub error: Option<String>,
    /// Claude logins of the machine (not subscriptions).
    pub claude: Vec<GroupView>,
    pub claude_error: Option<String>,
    pub go: Vec<GroupView>,
    pub go_error: Option<String>,
}

impl MachineUsage {
    fn empty(machine: &str, display_name: &str) -> Self {
        MachineUsage {
            machine: machine.to_string(),
            display_name: display_name.to_string(),
            note: None,
            error: None,
            claude: vec![],
            claude_error: None,
            go: vec![],
            go_error: None,
        }
    }

    /// Anything to show: own logins, a failed collector, or why the machine cannot answer.
    pub fn has_content(&self) -> bool {
        self.note.is_some()
            || self.error.is_some()
            || self.claude_error.is_some()
            || self.go_error.is_some()
            || !self.claude.is_empty()
            || !self.go.is_empty()
    }
}

fn window_views(windows: &[Window], now: f64) -> Vec<WindowView> {
    windows
        .iter()
        .filter(|w| plan_limits::SHOWN.contains(&w.id.as_str()))
        .map(|w| {
            let percent = w.percent.clamp(0.0, 100.0);
            let rate_limited = w.status == "rate-limited" || percent >= 100.0;
            let level = if rate_limited {
                "full"
            } else if percent >= 80.0 {
                "high"
            } else {
                ""
            };
            let reset = w
                .resets_at
                .map(|t| format!("resets in {} ({})", duration(t - now), fmt_time(t)))
                .unwrap_or_default();
            let hint = if rate_limited {
                if reset.is_empty() {
                    "limit reached".to_string()
                } else {
                    format!("limit reached · {reset}")
                }
            } else {
                reset
            };
            WindowView {
                label: if w.label.is_empty() {
                    w.id.clone()
                } else {
                    w.label.clone()
                },
                percent,
                percent_text: format!("{:.0}%", percent.round()),
                hint,
                level,
            }
        })
        .collect()
}

/// One `LimitGroup` → view. `via` prefixes the identity line (e.g. "via sources").
fn group_views(groups: &[LimitGroup], prefix: &str, now: f64) -> Vec<GroupView> {
    groups
        .iter()
        .map(|g| group_view(g, &format!("{prefix} {}", g.sources.join(", ")), now))
        .collect()
}

fn group_view(g: &LimitGroup, via: &str, now: f64) -> GroupView {
    let mut via = via.trim().to_string();
    if let Some(sub) = g.subscription.as_deref().filter(|s| !s.is_empty()) {
        via.push_str(&format!(" · {sub} plan"));
    }
    if !g.key_hint.is_empty() {
        via.push_str(&format!(" · key {}", g.key_hint));
    }
    let (note, is_error) = match &g.error {
        Some(e) if g.stale => {
            let since = g
                .windows_checked_at
                .map(|t| duration(now - t))
                .unwrap_or_default();
            (format!("{e} · showing data from {since} ago"), true)
        }
        Some(e) => (e.clone(), true),
        None => (
            format!(
                "checked {} ago",
                duration(now - g.checked_at.unwrap_or(now))
            ),
            false,
        ),
    };
    GroupView {
        via: via.trim_start_matches(" · ").to_string(),
        note,
        is_error,
        windows: window_views(&g.windows, now),
    }
}

/// Subscription names a collector group came from: `usage_cli.py` labels values found in agent
/// profiles `agent profile <entry>, <entry>`, subscriptions are the `sub_<id>` entries.
pub fn subscription_sources(sources: &[String]) -> Vec<String> {
    sources
        .iter()
        .filter_map(|s| s.strip_prefix("agent profile "))
        .flat_map(|rest| rest.split(','))
        .filter_map(|n| n.trim().strip_prefix(crate::secrets::SUBSCRIPTION_PREFIX))
        .map(String::from)
        .collect()
}

/// The usage of one configured subscription, shown once.
pub struct SubscriptionUsage {
    pub name: String,
    pub harness: String,
    pub cli: String,
    /// `(collector, limits)`: "Plan limits" (Claude), "OpenCode Go".
    pub groups: Vec<(&'static str, GroupView)>,
    pub note: Option<String>,
}

/// One entry per subscription: its limit windows as the portal asked them (`own`, per
/// subscription id), else from the first machine that reports them (a fresh answer preferred
/// over a stale or failed one).
pub fn subscription_usage(
    subs: &[crate::subscriptions::Subscription],
    own: &std::collections::BTreeMap<String, Vec<(&'static str, LimitGroup)>>,
    payloads: &[&Value],
    now: f64,
) -> Vec<SubscriptionUsage> {
    let collectors: [(&str, &'static str); 2] = [
        ("claude_limits", crate::limits::CLAUDE_LABEL),
        ("opencode_go", crate::limits::GO_LABEL),
    ];
    subs.iter()
        .map(|sub| {
            let mut groups = vec![];
            let mine = own.get(&sub.id).map(Vec::as_slice).unwrap_or_default();
            for (key, label) in collectors {
                let found: Vec<LimitGroup> = mine
                    .iter()
                    .filter(|(l, _)| *l == label)
                    .map(|(_, g)| g.clone())
                    .chain(
                        payloads
                            .iter()
                            .flat_map(|p| parse_list::<LimitGroup>(p.get(key)).0)
                            .filter(|g| subscription_sources(&g.sources).contains(&sub.id)),
                    )
                    .collect();
                let best = found
                    .iter()
                    .find(|g| g.error.is_none())
                    .or_else(|| found.iter().find(|g| !g.windows.is_empty()))
                    .or(found.first());
                if let Some(g) = best {
                    groups.push((label, group_view(g, "", now)));
                }
            }
            let note = if !groups.is_empty() {
                None
            } else if matches!(sub.harness.as_str(), "claude" | "opencode" | "pi" | "omp") {
                Some("No plan limits to show for this credential (only Claude subscription logins and OpenCode Go keys have them; a `claude setup-token` token cannot read plan limits).".to_string())
            } else {
                Some(format!("No usage source for {} yet.", sub.harness_label()))
            };
            SubscriptionUsage {
                name: sub.name.clone(),
                harness: sub.harness.clone(),
                cli: sub.harness_label(),
                groups,
                note,
            }
        })
        .collect()
}

/// Turns the machine's `/v1/usage` answer into the page's view: its own logins only.
pub fn machine_usage(machine: &str, display_name: &str, payload: &Value, now: f64) -> MachineUsage {
    // subscriptions are shown once at the top, not per machine
    let own = |mut groups: Vec<LimitGroup>| {
        groups.retain(|g| subscription_sources(&g.sources).is_empty());
        groups
    };
    let (claude_groups, claude_error) = parse_list::<LimitGroup>(payload.get("claude_limits"));
    let (go_groups, go_error) = parse_list::<LimitGroup>(payload.get("opencode_go"));
    MachineUsage {
        claude: group_views(&own(claude_groups), "", now),
        claude_error,
        go: group_views(&own(go_groups), "", now),
        go_error,
        ..MachineUsage::empty(machine, display_name)
    }
}

// ------------------------------------------------------------------ handler

async fn machines_of(st: &AppState, account: &Account) -> Result<Vec<Machine>, AppError> {
    let ns = api::account_namespace(&account.name_any());
    let mut items = Api::<Machine>::namespaced(st.0.kube.clone(), &ns)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    items.sort_by_key(|m| m.name_any());
    Ok(items)
}

/// The page; its content comes from [`data`] (loaded with a spinner).
async fn shell(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let Some(a) = st.0.account_of(&user).await? else {
        return Ok(Redirect::to("/account").into_response());
    };
    let machine_usage = Some(crate::machines::usage_for(&st, &a).await?);
    Ok(page(UsagePage {
        csrf: Some(user.csrf.clone()),
        user,
        machine_usage,
    })?
    .into_response())
}

#[derive(Deserialize, Default)]
struct DataQuery {
    /// Set by the Refresh button: ask the providers again (not more often than every 30 s).
    #[serde(default)]
    refresh: Option<String>,
}

async fn data(
    State(st): State<AppState>,
    User(user): User,
    Query(q): Query<DataQuery>,
) -> Result<Response, AppError> {
    let refresh = q.refresh.is_some();
    let Some(a) = st.0.account_of(&user).await? else {
        return Ok(Redirect::to("/account").into_response());
    };
    let acc = a.name_any();
    let (machines, stored) = tokio::join!(
        machines_of(&st, &a),
        crate::secrets::load_profiles(&st, &acc)
    );
    let (machines, stored) = (machines?, stored?);
    let ns = api::account_namespace(&a.name_any());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default();

    let portal = st.0.clone();
    let futures = machines.iter().map(|m| {
        let name = m.name_any();
        let display = m.spec.display_name.clone();
        let paused = m.spec.paused || m.metadata.deletion_timestamp.is_some();
        let ns = ns.clone();
        let portal = portal.clone();
        async move {
            if paused {
                return (
                    MachineUsage {
                        note: Some("Machine is paused; start it to see its own logins.".into()),
                        ..MachineUsage::empty(&name, &display)
                    },
                    None,
                );
            }
            match portal.agent_usage(&ns, &name).await {
                Ok(payload) => (machine_usage(&name, &display, &payload, now), Some(payload)),
                Err(e) => (
                    MachineUsage {
                        error: Some(e),
                        ..MachineUsage::empty(&name, &display)
                    },
                    None,
                ),
            }
        }
    });
    let subs = crate::subscriptions::subscriptions_of(&stored);
    let own = subs.iter().map(|sub| {
        let portal = portal.clone();
        async move {
            let groups =
                crate::limits::of_subscription(&portal.http, &portal.config, sub, refresh).await;
            (sub.id.clone(), groups)
        }
    });
    let ((machines, payloads), own): ((Vec<MachineUsage>, Vec<Option<Value>>), Vec<_>) = tokio::join!(
        async { join_all(futures).await.into_iter().unzip() },
        join_all(own)
    );
    let own = own.into_iter().collect();
    let payloads: Vec<&Value> = payloads.iter().flatten().collect();
    let subscriptions = subscription_usage(&subs, &own, &payloads, now);
    let machine_count = machines.len();
    let machines: Vec<MachineUsage> = machines.into_iter().filter(|m| m.has_content()).collect();
    Ok(Html(
        UsageData {
            subscriptions,
            machines,
            machine_count,
        }
        .render()?,
    )
    .into_response())
}

#[derive(Template)]
#[template(path = "usage.html")]
struct UsagePage {
    csrf: Option<String>,
    user: Session,
    machine_usage: Option<crate::machines::NavUsage>,
}

#[derive(Template)]
#[template(path = "_usage.html")]
struct UsageData {
    subscriptions: Vec<SubscriptionUsage>,
    /// Machines with own logins (or a reason they cannot answer).
    machines: Vec<MachineUsage>,
    /// All machines of the account.
    machine_count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        json!({
            "claude_limits": [{
                "id": "abc", "sources": ["claude"], "subscription": "max",
                "checked_at": 1797268700.0, "stale": false,
                "windows": [
                    {"id": "five_hour", "label": "5 hours", "percent": 42.5, "status": "ok",
                     "resets_at": 1797274800.0},
                    {"id": "seven_day", "label": "Week", "percent": 100, "status": "rate-limited"},
                    {"id": "seven_day_opus", "label": "Week · Opus", "percent": 3, "status": "ok"}
                ]
            }],
            "opencode_go": [{
                "id": "def", "sources": ["opencode"], "key_hint": "…abcd",
                "checked_at": 1797268600.0, "stale": true, "error": "provider not reachable",
                "windows": [{"id": "rolling", "label": "5 hours", "percent": 10, "status": "ok",
                             "resets_at": 1797274800.0},
                            {"id": "monthly", "label": "Month", "percent": 55, "status": "ok"}]
            }]
        })
    }

    #[test]
    fn maps_the_payload_to_the_page() {
        let now = 1797268800.0;
        let m = machine_usage("web", "alice · web", &payload(), now);
        assert!(m.error.is_none() && m.has_content());
        assert_eq!(m.claude.len(), 1);
        let c = &m.claude[0];
        assert_eq!(c.via, "claude · max plan");
        assert_eq!(c.windows.len(), 2, "only 5 hours and week");
        assert_eq!(c.windows[0].percent_text, "43%");
        assert_eq!(c.windows[0].level, "");
        assert!(c.windows[0].hint.contains("resets in 1h 40m"));
        assert_eq!(c.windows[1].level, "full");
        assert!(c.windows[1].hint.starts_with("limit reached"));
        // OpenCode Go keeps the last good windows (with its monthly cap) and says it is stale
        assert_eq!(m.go.len(), 1);
        assert!(m.go[0].is_error);
        assert!(m.go[0].note.contains("showing data from"));
        assert!(m.go[0].via.contains("key …abcd"));
        assert_eq!(m.go[0].windows[0].percent_text, "10%");
        assert_eq!(m.go[0].windows[1].label, "Month");
        // no own logins: nothing to show
        assert!(!machine_usage("web", "web", &json!({}), now).has_content());
    }

    #[test]
    fn subscriptions_are_shown_once() {
        let now = 1797268800.0;
        let group = |sources: Value, pct: f64, err: Value| {
            json!({"id": "x", "sources": sources, "subscription": "max", "checked_at": now,
                   "error": err, "windows": [{"id": "five_hour", "label": "5 hours", "percent": pct}]})
        };
        // two machines see the same subscription token; the first one has a failed check
        let a = json!({"claude_limits": [
            group(json!(["agent profile sub_claude_max"]), 10.0, json!("unreachable")),
            group(json!(["claude"]), 50.0, Value::Null),
        ]});
        let b = json!({"claude_limits": [group(json!(["agent profile gh, sub_claude_max"]), 20.0, Value::Null)],
                       "opencode_go": {"error": "boom"}});
        let sub = |name: &str, harness: &str| crate::subscriptions::Subscription {
            id: format!("{harness}_{name}"),
            name: name.into(),
            harness: harness.into(),
            ..Default::default()
        };
        let subs = [
            sub("max", "claude"),
            sub("team", "codex"),
            sub("idle", "claude"),
        ];
        let none = std::collections::BTreeMap::new();
        let u = subscription_usage(&subs, &none, &[&a, &b], now);
        assert_eq!(u.len(), 3);
        assert_eq!(u[0].groups.len(), 1);
        assert_eq!(u[0].groups[0].0, "Plan limits");
        assert_eq!(u[0].groups[0].1.windows[0].percent_text, "20%"); // the fresh answer
        assert_eq!(u[0].groups[0].1.via, "max plan");
        assert!(u[1].note.as_deref().unwrap().contains("Codex"));
        assert!(u[2].note.as_deref().unwrap().contains("No plan limits"));
        // the portal's own answer wins over the machines'
        let own_group = crate::usage::LimitGroup {
            windows: vec![Window {
                id: "five_hour".into(),
                label: "5 hours".into(),
                percent: 7.0,
                ..Default::default()
            }],
            checked_at: Some(now),
            ..Default::default()
        };
        let own = std::collections::BTreeMap::from([(
            "claude_idle".to_string(),
            vec![(crate::limits::CLAUDE_LABEL, own_group)],
        )]);
        let u = subscription_usage(&subs, &own, &[], now);
        assert_eq!(u[2].groups[0].1.windows[0].percent_text, "7%");
        assert!(u[0].note.as_deref().unwrap().contains("No plan limits"));
        // the machine section keeps only its own logins
        let m = machine_usage("web", "web", &a, now);
        assert_eq!(m.claude.len(), 1);
        assert_eq!(m.claude[0].windows[0].percent_text, "50%");
        assert_eq!(
            subscription_sources(&["agent profile gh, sub_a".into(), "claude".into()]),
            ["a"]
        );
    }

    #[test]
    fn failed_collectors_are_shown_not_hidden() {
        let p = json!({
            "claude_limits": {"error": "claude_limits: boom"},
            "opencode_go": {"error": "opencode_go: boom"}
        });
        let m = machine_usage("web", "web", &p, 0.0);
        assert!(m.has_content());
        assert!(m.claude_error.as_deref().unwrap().contains("boom"));
        assert!(m.go_error.as_deref().unwrap().contains("boom"));
        assert!(m.go.is_empty() && m.claude.is_empty());
    }

    #[test]
    fn duration_formatting() {
        assert_eq!(duration(0.0), "0s");
        assert_eq!(duration(59.0), "59s");
        assert_eq!(duration(60.0), "1m");
        assert_eq!(duration(3600.0 + 20.0 * 60.0), "1h 20m");
        assert_eq!(duration(2.0 * 86400.0 + 4.0 * 3600.0), "2d 4h");
        assert_eq!(duration(-5.0), "0s");
        assert_eq!(fmt_time(0.0), "1970-01-01 00:00 UTC");
    }

    #[test]
    fn malformed_list_items_do_not_hide_good_groups() {
        let groups: Vec<LimitGroup> = parse_list(Some(&json!([
            {"checked_at": 1.0, "windows": []},
            "bad-item",
            {"checked_at": 2.0, "windows": []}
        ])))
        .0;
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].checked_at, Some(2.0));
    }
}
