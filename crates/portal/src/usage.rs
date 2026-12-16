//! Usage statistics (`/usage`): how much of the Claude Code and OpenCode Go plans is used.
//!
//! The collectors are ported from `niki-on-github/multica-agent-runtime`'s web UI (MIT): the
//! machine image carries `agents_info.py` (Claude Code usage from its session transcripts, Claude
//! plan limits via Anthropic's OAuth usage endpoint, OpenCode Go windows via OpenCode's usage
//! endpoint) and `usage_cli.py` prints them as JSON. `fleet-agent` runs that script
//! (`GET /v1/usage`, cached) and this module fetches it for every machine of the account and
//! renders it. No token is configured in the portal: the collectors read the CLIs' own logins on
//! the machine, exactly as the web UI did.
//!
//! Subscriptions (`crate::subscriptions`) come first: the plan limits of each configured
//! subscription are shown once, asked by the portal itself with the subscription's credential
//! (`crate::limits`), so they show without a running machine. Only when the portal cannot answer
//! for a subscription, the first machine that reports it (`usage_cli.py` labels profile tokens
//! `agent profile sub_<name>`) is used. The machine sections below show what is not a
//! subscription: the machine's own CLI logins and the token usage from its transcripts.
//!
//! The page itself renders at once; its content (`/usage/data`) is loaded with a spinner, since
//! asking every machine can take seconds.
//!
//! Adding another provider is a collector in `agents_info.py` + `usage_cli.py` and a section here.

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

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Login {
    #[serde(default)]
    pub logged_in: bool,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub subscription: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Totals {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub messages: u64,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub sessions: u64,
}

impl Totals {
    pub fn breakdown(&self) -> String {
        format!(
            "in {} · out {} · cache write {} · cache read {}",
            tokens(self.input),
            tokens(self.output),
            tokens(self.cache_write),
            tokens(self.cache_read)
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Block {
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub end: f64,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Windows {
    #[serde(default)]
    pub today: Totals,
    #[serde(rename = "7d", default)]
    pub seven_days: Totals,
    #[serde(rename = "30d", default)]
    pub thirty_days: Totals,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Daily {
    #[serde(default)]
    pub day: f64,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ModelUsage {
    #[serde(default)]
    pub model: String,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Claude {
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub login: Login,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub block: Option<Block>,
    #[serde(default)]
    pub windows: Windows,
    #[serde(default)]
    pub daily: Vec<Daily>,
    #[serde(default)]
    pub models_7d: Vec<ModelUsage>,
    #[serde(default)]
    pub last_activity: Option<f64>,
}

/// One limit window of a Claude login or an OpenCode Go key (`percent` 0–100).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Window {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub percent: f64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub resets_at: Option<f64>,
}

/// Limit windows of one Claude login (`claude_limits`) or one OpenCode Go key (`opencode_go`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct LimitGroup {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub subscription: Option<String>,
    #[serde(default)]
    pub key_hint: String,
    #[serde(default)]
    pub checked_at: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub windows: Vec<Window>,
    #[serde(default)]
    pub windows_checked_at: Option<f64>,
}

/// A collector that may have failed as a whole (`{"error": "..."}`) instead of returning a list.
pub fn parse_list<T: serde::de::DeserializeOwned>(v: Option<&Value>) -> (Vec<T>, Option<String>) {
    match v {
        None | Some(Value::Null) => (vec![], None),
        Some(Value::Array(_)) => (
            serde_json::from_value(v.cloned().unwrap_or(Value::Null)).unwrap_or_default(),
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

/// `12`, `1.2k`, `3.45M`, `1.20B` (like the web UI).
pub fn tokens(n: u64) -> String {
    let v = n as f64;
    if v >= 1e9 {
        format!("{:.2}B", v / 1e9)
    } else if v >= 1e6 {
        if v >= 1e7 {
            format!("{:.1}M", v / 1e6)
        } else {
            format!("{:.2}M", v / 1e6)
        }
    } else if v >= 1e3 {
        if v >= 1e4 {
            format!("{:.0}k", v / 1e3)
        } else {
            format!("{:.1}k", v / 1e3)
        }
    } else {
        format!("{n}")
    }
}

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

/// `12-14` (UTC).
pub fn day_label(epoch: f64) -> String {
    match OffsetDateTime::from_unix_timestamp(epoch.round() as i64) {
        Ok(d) => format!("{:02}-{:02}", d.month() as u8, d.day()),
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

pub struct TileView {
    pub label: String,
    pub value: String,
    pub hint: String,
    pub title: String,
}

pub struct DailyView {
    pub label: String,
    pub value: String,
    pub hint: String,
    pub total: u64,
    pub max: u64,
}

pub struct ClaudeView {
    pub logged_in: bool,
    pub login_line: String,
    pub sources: String,
    pub limits: Vec<GroupView>,
    pub limits_error: Option<String>,
    pub tiles: Vec<TileView>,
    pub models: Vec<String>,
    pub daily: Vec<DailyView>,
    pub error: Option<String>,
}

pub struct MachineUsage {
    pub machine: String,
    pub display_name: String,
    pub note: Option<String>,
    pub error: Option<String>,
    pub claude: Option<ClaudeView>,
    pub go: Vec<GroupView>,
    pub go_error: Option<String>,
}

fn window_views(windows: &[Window], now: f64) -> Vec<WindowView> {
    windows
        .iter()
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
/// profiles `agent profile <entry>, <entry>`, subscriptions are the `sub_<name>` entries.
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
/// subscription name), else from the first machine that reports them (a fresh answer preferred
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
            let mine = own.get(&sub.name).map(Vec::as_slice).unwrap_or_default();
            for (key, label) in collectors {
                let found: Vec<LimitGroup> = mine
                    .iter()
                    .filter(|(l, _)| *l == label)
                    .map(|(_, g)| g.clone())
                    .chain(
                        payloads
                            .iter()
                            .flat_map(|p| parse_list::<LimitGroup>(p.get(key)).0)
                            .filter(|g| subscription_sources(&g.sources).contains(&sub.name)),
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
                Some("No plan limits to show for this credential (only Claude subscription logins and OpenCode Go keys have them; a `claude setup-token` token cannot read plan limits — the token usage of the machines below still counts).".to_string())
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

/// Turns the machine's `/v1/usage` answer into the page's view.
pub fn machine_usage(machine: &str, display_name: &str, payload: &Value, now: f64) -> MachineUsage {
    let claude: Claude =
        serde_json::from_value(payload.get("claude").cloned().unwrap_or(Value::Null))
            .unwrap_or_default();
    // subscriptions are shown once at the top, not per machine
    let own = |mut groups: Vec<LimitGroup>| {
        groups.retain(|g| subscription_sources(&g.sources).is_empty());
        groups
    };
    let (limit_groups, limits_error) = parse_list::<LimitGroup>(payload.get("claude_limits"));
    let (go_groups, go_error) = parse_list::<LimitGroup>(payload.get("opencode_go"));
    let (limit_groups, go_groups) = (own(limit_groups), own(go_groups));

    let limits = group_views(&limit_groups, "plan limits ·", now);

    // the API's reset time beats the estimate from transcript timestamps (one login only)
    let api_reset = if limit_groups.len() == 1 {
        limit_groups[0]
            .windows
            .iter()
            .find(|w| w.id == "five_hour")
            .and_then(|w| w.resets_at)
    } else {
        None
    };

    let tile = |label: &str, totals: &Totals, hint: String| TileView {
        label: label.to_string(),
        value: tokens(totals.total),
        hint,
        title: totals.breakdown(),
    };
    let mut tiles = Vec::with_capacity(4);
    match &claude.block {
        Some(b) => {
            let end = api_reset.filter(|t| *t > now).unwrap_or(b.end);
            tiles.push(TileView {
                label: "Current 5-hour block".into(),
                value: tokens(b.totals.total),
                hint: format!(
                    "{} responses · resets in {}",
                    b.totals.messages,
                    duration(end - now)
                ),
                title: b.totals.breakdown(),
            });
        }
        None => tiles.push(TileView {
            label: "Current 5-hour block".into(),
            value: "–".into(),
            hint: "no activity in the last 5 h".into(),
            title: String::new(),
        }),
    }
    let w = &claude.windows;
    tiles.push(tile(
        "Today",
        &w.today,
        format!(
            "{} responses · out {}",
            w.today.messages,
            tokens(w.today.output)
        ),
    ));
    tiles.push(tile(
        "Last 7 days",
        &w.seven_days,
        format!(
            "{} session{} · out {}",
            w.seven_days.sessions,
            if w.seven_days.sessions == 1 { "" } else { "s" },
            tokens(w.seven_days.output)
        ),
    ));
    tiles.push(tile(
        "Last 30 days",
        &w.thirty_days,
        format!(
            "{} responses · out {}",
            w.thirty_days.messages,
            tokens(w.thirty_days.output)
        ),
    ));

    let models: Vec<String> = claude
        .models_7d
        .iter()
        .take(3)
        .map(|m| format!("{} {}", m.model, tokens(m.totals.total)))
        .collect();
    let max = claude
        .daily
        .iter()
        .map(|d| d.totals.total)
        .max()
        .unwrap_or(1)
        .max(1);
    let daily: Vec<DailyView> = claude
        .daily
        .iter()
        .map(|d| DailyView {
            label: day_label(d.day),
            value: tokens(d.totals.total),
            hint: format!("{} responses", d.totals.messages),
            total: d.totals.total,
            max,
        })
        .collect();

    let login_line = if claude.login.logged_in {
        format!(
            "logged in · {}{}",
            claude.login.method,
            claude
                .login
                .subscription
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!(" · {s} plan"))
                .unwrap_or_default()
        )
    } else {
        let mut s = "not logged in".to_string();
        if let Some(h) = claude.login.hint.as_deref().filter(|h| !h.is_empty()) {
            s.push_str(&format!(" ({h})"));
        }
        s
    };

    MachineUsage {
        machine: machine.to_string(),
        display_name: display_name.to_string(),
        note: None,
        error: None,
        claude: Some(ClaudeView {
            logged_in: claude.login.logged_in,
            login_line,
            sources: claude.sources.join(", "),
            limits,
            limits_error,
            tiles,
            models,
            daily,
            error: claude.error,
        }),
        go: group_views(&go_groups, "via", now),
        go_error,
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
    if st.0.account_of(&user).await?.is_none() {
        return Ok(Redirect::to("/account").into_response());
    }
    Ok(page(UsagePage {
        csrf: Some(user.csrf.clone()),
        user,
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
                        machine: name.clone(),
                        display_name: display,
                        note: Some("Machine is paused; start it to see usage.".into()),
                        error: None,
                        claude: None,
                        go: vec![],
                        go_error: None,
                    },
                    None,
                );
            }
            match portal.agent_usage(&ns, &name).await {
                Ok(payload) => (machine_usage(&name, &display, &payload, now), Some(payload)),
                Err(e) => (
                    MachineUsage {
                        machine: name.clone(),
                        display_name: display,
                        note: None,
                        error: Some(e),
                        claude: None,
                        go: vec![],
                        go_error: None,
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
            (sub.name.clone(), groups)
        }
    });
    let ((machines, payloads), own): ((Vec<MachineUsage>, Vec<Option<Value>>), Vec<_>) = tokio::join!(
        async { join_all(futures).await.into_iter().unzip() },
        join_all(own)
    );
    let own = own.into_iter().collect();
    let payloads: Vec<&Value> = payloads.iter().flatten().collect();
    let subscriptions = subscription_usage(&subs, &own, &payloads, now);
    Ok(Html(
        UsageData {
            subscriptions,
            machines,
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
}

#[derive(Template)]
#[template(path = "_usage.html")]
struct UsageData {
    subscriptions: Vec<SubscriptionUsage>,
    machines: Vec<MachineUsage>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload() -> Value {
        json!({
            "claude": {
                "generated_at": 1797268800.0,
                "login": {"logged_in": true, "method": "subscription login", "subscription": "max"},
                "sources": ["/home/agent/.claude"],
                "block": {"start": 1797256800.0, "end": 1797274800.0,
                          "input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                          "messages": 2, "total": 1350, "sessions": 1},
                "windows": {
                    "today": {"input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                              "messages": 3, "total": 1350, "sessions": 1},
                    "7d": {"input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                           "messages": 3, "total": 1350, "sessions": 1},
                    "30d": {"input": 10, "output": 125, "cache_write": 100, "cache_read": 1000,
                            "messages": 3, "total": 1350, "sessions": 1}
                },
                "daily": [{"day": 1797206400.0, "input": 10, "output": 125,
                           "cache_write": 100, "cache_read": 1000,
                           "messages": 3, "total": 1350, "sessions": 1}],
                "models_7d": [{"model": "claude-opus-5-5", "input": 10, "output": 125,
                               "cache_write": 100, "cache_read": 1000,
                               "messages": 3, "total": 1350, "sessions": 1}]
            },
            "claude_limits": [{
                "id": "abc", "sources": ["claude"], "subscription": "max",
                "checked_at": 1797268700.0, "stale": false,
                "windows": [
                    {"id": "five_hour", "label": "5 hours", "percent": 42.5, "status": "ok",
                     "resets_at": 1797274800.0},
                    {"id": "seven_day", "label": "Week", "percent": 100, "status": "rate-limited"}
                ]
            }],
            "opencode_go": [{
                "id": "def", "sources": ["opencode"], "key_hint": "…abcd",
                "checked_at": 1797268600.0, "stale": true, "error": "unreachable: timeout",
                "windows": [{"id": "rolling", "label": "5 hours", "percent": 10, "status": "ok",
                             "resets_at": 1797274800.0}]
            }]
        })
    }

    #[test]
    fn maps_the_payload_to_the_page() {
        let now = 1797268800.0;
        let m = machine_usage("web", "alice · web", &payload(), now);
        assert!(m.error.is_none());
        let c = m.claude.unwrap();
        assert!(c.logged_in);
        assert_eq!(c.login_line, "logged in · subscription login · max plan");
        assert_eq!(c.limits.len(), 1);
        assert_eq!(c.limits[0].windows[0].percent_text, "43%");
        assert_eq!(c.limits[0].windows[0].level, "");
        assert!(c.limits[0].windows[0].hint.contains("resets in 1h 40m"));
        assert_eq!(c.limits[0].windows[1].level, "full");
        assert!(c.limits[0].windows[1].hint.starts_with("limit reached"));
        assert_eq!(c.tiles.len(), 4);
        assert_eq!(c.tiles[0].label, "Current 5-hour block");
        assert_eq!(c.tiles[0].value, "1.4k");
        assert_eq!(c.models, ["claude-opus-5-5 1.4k"]);
        assert_eq!(c.daily.len(), 1);
        assert_eq!(c.daily[0].label, "12-14");
        // OpenCode Go keeps the last good windows and says it is stale
        assert_eq!(m.go.len(), 1);
        assert!(m.go[0].is_error);
        assert!(m.go[0].note.contains("showing data from"));
        assert!(m.go[0].via.contains("key …abcd"));
        assert_eq!(m.go[0].windows[0].percent_text, "10%");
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
            group(json!(["agent profile sub_max"]), 10.0, json!("unreachable")),
            group(json!(["claude"]), 50.0, Value::Null),
        ]});
        let b = json!({"claude_limits": [group(json!(["agent profile gh, sub_max"]), 20.0, Value::Null)],
                       "opencode_go": {"error": "boom"}});
        let sub = |name: &str, harness: &str| crate::subscriptions::Subscription {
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
            "idle".to_string(),
            vec![(crate::limits::CLAUDE_LABEL, own_group)],
        )]);
        let u = subscription_usage(&subs, &own, &[], now);
        assert_eq!(u[2].groups[0].1.windows[0].percent_text, "7%");
        assert!(u[0].note.as_deref().unwrap().contains("No plan limits"));
        // the machine section keeps only its own logins
        let m = machine_usage("web", "web", &a, now);
        let c = m.claude.unwrap();
        assert_eq!(c.limits.len(), 1);
        assert_eq!(c.limits[0].windows[0].percent_text, "50%");
        assert_eq!(
            subscription_sources(&["agent profile gh, sub_a".into(), "claude".into()]),
            ["a"]
        );
    }

    #[test]
    fn failed_collectors_are_shown_not_hidden() {
        let p = json!({
            "claude": {"error": "claude: OSError: disk"},
            "claude_limits": {"error": "claude_limits: boom"},
            "opencode_go": {"error": "opencode_go: boom"}
        });
        let m = machine_usage("web", "web", &p, 0.0);
        let c = m.claude.unwrap();
        assert!(c.error.as_deref().unwrap().contains("disk"));
        assert_eq!(c.tiles.len(), 4);
        assert!(c.limits_error.as_deref().unwrap().contains("boom"));
        assert!(m.go_error.as_deref().unwrap().contains("boom"));
        assert!(m.go.is_empty());
    }

    #[test]
    fn token_and_duration_formatting() {
        assert_eq!(tokens(12), "12");
        assert_eq!(tokens(1234), "1.2k");
        assert_eq!(tokens(12345), "12k");
        assert_eq!(tokens(1_234_567), "1.23M");
        assert_eq!(tokens(12_345_678), "12.3M");
        assert_eq!(tokens(1_234_567_890), "1.23B");
        assert_eq!(duration(0.0), "0s");
        assert_eq!(duration(59.0), "59s");
        assert_eq!(duration(60.0), "1m");
        assert_eq!(duration(3600.0 + 20.0 * 60.0), "1h 20m");
        assert_eq!(duration(2.0 * 86400.0 + 4.0 * 3600.0), "2d 4h");
        assert_eq!(duration(-5.0), "0s");
        assert_eq!(fmt_time(0.0), "1970-01-01 00:00 UTC");
        assert_eq!(day_label(1797206400.0), "12-14");
    }
}
