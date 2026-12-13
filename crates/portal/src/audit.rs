//! Audit log (plan main.typ L450, L604): portal and terminal events.
//!
//! Every event is logged (target `audit`) and, when `FLEET_PORTAL_AUDIT_DIR` is set, appended to a
//! daily JSONL file `audit-YYYY-MM-DD.jsonl` there. Files older than `FLEET_RETENTION_AUDIT_LOG`
//! are removed when a new day's file starts.

use std::path::PathBuf;
use std::time::Duration;

use askama::Template;
use axum::Router;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::session::{Session, User};
use crate::{AppError, AppState, page};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Event {
    /// RFC 3339, UTC.
    pub time: String,
    /// `<provider>/<subject>`
    pub actor: String,
    pub email: String,
    /// e.g. `terminal.open`, `machine.create`
    pub action: String,
    /// e.g. `fleet-alice-1a2b3c/web`
    pub target: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

pub struct Audit {
    dir: Option<PathBuf>,
    retention: Duration,
    /// Day of the file last written (prune once per day).
    day: Mutex<String>,
}

fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

fn day_of(t: time::OffsetDateTime) -> String {
    format!("{:04}-{:02}-{:02}", t.year(), t.month() as u8, t.day())
}

fn rfc3339(t: time::OffsetDateTime) -> String {
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        day_of(t),
        t.hour(),
        t.minute(),
        t.second()
    )
}

impl Audit {
    pub fn new(dir: Option<PathBuf>, retention: Duration) -> Self {
        Self {
            dir,
            retention,
            day: Mutex::new(String::new()),
        }
    }

    pub fn event(user: &Session, action: &str, target: &str, detail: impl Into<String>) -> Event {
        Event {
            time: rfc3339(now()),
            actor: format!("{}/{}", user.provider, user.subject),
            email: user.email.clone(),
            action: action.into(),
            target: target.into(),
            detail: detail.into(),
        }
    }

    pub async fn record(&self, ev: Event) {
        tracing::info!(
            target: "audit",
            actor = %ev.actor, email = %ev.email, action = %ev.action, target = %ev.target,
            detail = %ev.detail, "audit"
        );
        let Some(dir) = &self.dir else { return };
        let today = day_of(now());
        let mut day = self.day.lock().await;
        if *day != today {
            *day = today.clone();
            self.prune().await;
        }
        let line = serde_json::to_string(&ev).expect("event serializes") + "\n";
        let path = dir.join(format!("audit-{today}.jsonl"));
        let res = async {
            let mut f = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .await?;
            f.write_all(line.as_bytes()).await
        }
        .await;
        if let Err(e) = res {
            tracing::warn!(path = %path.display(), error = %e, "audit log not written");
        }
    }

    /// Removes daily files older than the retention.
    async fn prune(&self) {
        let Some(dir) = &self.dir else { return };
        let cutoff = day_of(now() - self.retention);
        let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
            return;
        };
        while let Ok(Some(e)) = rd.next_entry().await {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(d) = name
                .strip_prefix("audit-")
                .and_then(|n| n.strip_suffix(".jsonl"))
                && d < cutoff.as_str()
            {
                let _ = tokio::fs::remove_file(e.path()).await;
            }
        }
    }

    /// Newest events first, at most `limit`, optionally filtered (audit page).
    pub async fn recent_where(&self, limit: usize, keep: impl Fn(&Event) -> bool) -> Vec<Event> {
        let Some(dir) = &self.dir else { return vec![] };
        let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
            return vec![];
        };
        let mut files = vec![];
        while let Ok(Some(e)) = rd.next_entry().await {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("audit-") && n.ends_with(".jsonl") {
                files.push(e.path());
            }
        }
        files.sort();
        let mut out = vec![];
        for f in files.iter().rev() {
            let Ok(text) = tokio::fs::read_to_string(f).await else {
                continue;
            };
            for line in text.lines().rev() {
                if let Ok(ev) = serde_json::from_str::<Event>(line)
                    && keep(&ev)
                {
                    out.push(ev);
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
        out
    }

    /// Newest events first, at most `limit`.
    pub async fn recent(&self, limit: usize) -> Vec<Event> {
        self.recent_where(limit, |_| true).await
    }
}

/// Case-insensitive `contains`, empty pattern matches everything.
pub fn matches(value: &str, pattern: &str) -> bool {
    pattern.is_empty() || value.to_lowercase().contains(&pattern.to_lowercase())
}

#[derive(Deserialize, Default)]
pub struct Filter {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub who: String,
}

impl Filter {
    pub fn keep(&self, e: &Event) -> bool {
        matches(&e.action, &self.action)
            && (matches(&e.email, &self.who) || matches(&e.actor, &self.who))
    }
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/audit", get(page_handler))
}

#[derive(Template)]
#[template(path = "audit.html")]
struct AuditPage {
    csrf: Option<String>,
    user: Session,
    events: Vec<Event>,
    action: String,
    who: String,
    limit: usize,
    dir: bool,
}

/// The audit log on its own page (admins only: it covers every account).
async fn page_handler(
    State(st): State<AppState>,
    User(user): User,
    Query(q): Query<Filter>,
) -> Result<Response, AppError> {
    if !user.admin {
        return Err(AppError(
            axum::http::StatusCode::FORBIDDEN,
            "The audit log is for admins.".into(),
        ));
    }
    const LIMIT: usize = 500;
    let events = st.0.audit.recent_where(LIMIT, |e| q.keep(e)).await;
    Ok(page(AuditPage {
        csrf: Some(user.csrf.clone()),
        user,
        events,
        action: q.action,
        who: q.who,
        limit: LIMIT,
        dir: st.0.config.portal_audit_dir.is_some(),
    })?
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_reads_and_prunes() {
        let dir =
            std::env::temp_dir().join(format!("audit-test-{}", crate::session::random_token()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(dir.join("audit-2000-01-01.jsonl"), "{}\n")
            .await
            .unwrap();
        let a = Audit::new(Some(dir.clone()), Duration::from_secs(90 * 86400));
        let u = Session::new("kanidm", "s1", "a@x", "A", false, Duration::from_secs(60));
        a.record(Audit::event(&u, "terminal.open", "fleet-a/web", "shell"))
            .await;
        a.record(Audit::event(&u, "terminal.close", "fleet-a/web", ""))
            .await;
        assert!(!dir.join("audit-2000-01-01.jsonl").exists());
        let r = a.recent(10).await;
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].action, "terminal.close");
        assert_eq!(r[1].actor, "kanidm/s1");
        assert_eq!(r[1].time.len(), 20);
        assert_eq!(a.recent(1).await.len(), 1);
        let f = Filter {
            action: "TERMINAL".into(),
            who: "a@x".into(),
        };
        let r = a.recent_where(10, |e| f.keep(e)).await;
        assert_eq!(r.len(), 2);
        let f = Filter {
            action: "open".into(),
            who: String::new(),
        };
        assert_eq!(a.recent_where(10, |e| f.keep(e)).await.len(), 1);
        assert!(matches("Machine.Create", ""));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        assert!(Audit::new(None, Duration::ZERO).recent(5).await.is_empty());
    }
}
