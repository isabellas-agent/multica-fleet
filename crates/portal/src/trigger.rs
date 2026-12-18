//! Plan-limit fallback trigger: when an agent's subscription is out of plan limit, its open issues
//! are reassigned along the per-agent fallback chain stored in `agents.map`.

use std::collections::HashSet;
use std::time::Duration;

use k8s_openapi::api::core::v1::Secret;
use kube::ResourceExt;
use kube::api::{Api, ListParams};
use serde_json::Value;

use crate::agents::fallback_agents_of;
use crate::secrets::AGENTS_ENTRY;
use crate::subscriptions::subscriptions_of;

pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);

/// Starts the background loop on the current Tokio runtime. Tests do not call this.
pub fn spawn(kube: kube::Client, http: reqwest::Client, config: api::Config) {
    tokio::spawn(async move {
        if config.portal_fallback_check.is_zero() {
            return;
        }
        let mut tick = tokio::time::interval(config.portal_fallback_check);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(e) = check_once(&kube, &http, &config).await {
                tracing::warn!(error = %e, "handoff fallback check failed");
            }
        }
    });
}

pub async fn check_once(
    kube: &kube::Client,
    http: &reqwest::Client,
    config: &api::Config,
) -> Result<(), String> {
    let accounts = Api::<api::Account>::all(kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| e.to_string())?
        .items;
    let mut keep: Vec<(plan_limits::Kind, String)> = Vec::new();
    for account in accounts {
        if let Err(e) = check_account(kube, http, config, &account, &mut keep).await {
            tracing::warn!(account = %account.name_any(), error = %e, "handoff fallback account skipped");
        }
    }
    crate::limits::retain_trigger(&keep);
    Ok(())
}

async fn check_account(
    kube: &kube::Client,
    http: &reqwest::Client,
    config: &api::Config,
    account: &api::Account,
    keep: &mut Vec<(plan_limits::Kind, String)>,
) -> Result<(), String> {
    let acc = account.name_any();
    let secret = Api::<Secret>::namespaced(kube.clone(), api::SYSTEM_NAMESPACE)
        .get_opt(&crate::secrets::env_profiles_secret_name(&acc))
        .await
        .map_err(|e| e.to_string())?;
    let stored = crate::secrets::profiles_of(secret.as_ref());
    let subs = subscriptions_of(&stored);
    for sub in &subs {
        keep.extend(crate::limits::credentials(sub, plan_limits::now_secs()));
    }
    let Some(map) = stored.get(AGENTS_ENTRY).and_then(Value::as_object) else {
        return Ok(());
    };
    if !map.values().any(|e| {
        e.get("fallbackAgents")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
    }) {
        return Ok(());
    }

    // Which subscriptions are currently at their plan limit (Claude / OpenCode Go).
    let mut exhausted: HashSet<String> = HashSet::new();
    for sub in &subs {
        let groups = crate::limits::of_subscription_for_trigger(http, config, sub, false).await;
        let rate_limited = groups.iter().any(|(_, g)| {
            g.error.is_none()
                && !g.stale
                && g.windows
                    .iter()
                    .any(|w| w.status == "rate-limited" || w.percent >= 100.0)
        });
        if rate_limited {
            exhausted.insert(sub.name.clone());
        }
    }
    if exhausted.is_empty() {
        return Ok(());
    }

    let key_ref = &account.spec.multica.key_secret_ref;
    if key_ref.namespace != api::SYSTEM_NAMESPACE {
        return Ok(());
    }
    let key = Api::<Secret>::namespaced(kube.clone(), api::SYSTEM_NAMESPACE)
        .get_opt(&key_ref.name)
        .await
        .map_err(|e| e.to_string())?
        .and_then(|s| s.data)
        .and_then(|mut d| d.remove("token"))
        .map(|b| String::from_utf8_lossy(&b.0).into_owned())
        .filter(|k| !k.trim().is_empty());
    let Some(key) = key else {
        return Ok(());
    };
    let client = multica_client::Client::with_http(http.clone(), &config.multica_server_url, key);
    let workspaces = client.workspaces().await.map_err(|e| e.reason())?;
    for ws in workspaces {
        let agents = match client.agents(&ws.id).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(workspace = %ws.id, error = %e.reason(), "fallback: agents");
                continue;
            }
        };
        let known: HashSet<String> = agents.iter().map(|a| a.id.clone()).collect();
        let sub_of = |id: &str| -> String {
            map.get(id)
                .and_then(|e| e.get("subscription"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let issues = match client.open_issues(&ws.id).await {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!(workspace = %ws.id, error = %e.reason(), "fallback: issues");
                continue;
            }
        };
        for issue in issues {
            if issue.assignee_type.as_deref() != Some("agent") {
                continue;
            }
            let Some(agent_id) = issue.assignee_id.as_deref() else {
                continue;
            };
            if matches!(
                issue.status_category.as_str(),
                "done" | "cancelled" | "in_review"
            ) {
                continue;
            }
            let sub = sub_of(agent_id);
            if sub.is_empty() || !exhausted.contains(&sub) {
                continue;
            }
            let fallback = fallback_agents_of(&stored, agent_id)
                .into_iter()
                .find(|id| {
                    id != agent_id && known.contains(id) && {
                        let s = sub_of(id);
                        s.is_empty() || !exhausted.contains(&s)
                    }
                });
            let Some(fallback) = fallback else {
                continue;
            };
            match client.assign_issue(&ws.id, &issue.id, &fallback).await {
                Ok(_) => tracing::info!(
                    workspace = %ws.id,
                    issue = %issue.identifier,
                    from = %agent_id,
                    to = %fallback,
                    "handoff fallback: reassigned issue"
                ),
                Err(e) => tracing::warn!(
                    workspace = %ws.id,
                    issue = %issue.identifier,
                    error = %e.reason(),
                    "handoff fallback: reassign failed"
                ),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn limit_detection_uses_status_or_percent() {
        let groups = [(
            "Plan limits",
            plan_limits::LimitGroup {
                windows: vec![plan_limits::Window {
                    percent: 20.0,
                    status: "ok".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )];
        let limited = groups.iter().any(|(_, g)| {
            g.windows
                .iter()
                .any(|w| w.status == "rate-limited" || w.percent >= 100.0)
        });
        assert!(!limited);
        let groups = [(
            "Plan limits",
            plan_limits::LimitGroup {
                windows: vec![plan_limits::Window {
                    percent: 100.0,
                    status: "rate-limited".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )];
        let limited = groups.iter().any(|(_, g)| {
            g.windows
                .iter()
                .any(|w| w.status == "rate-limited" || w.percent >= 100.0)
        });
        assert!(limited);
    }

    #[test]
    fn agents_map_entries_are_read() {
        let mut map = serde_json::Map::new();
        map.insert(
            "a1".into(),
            serde_json::json!({"subscription":"max","fallbackAgents":["a2"]}),
        );
        map.insert("a2".into(), serde_json::json!({"subscription":"go"}));
        let mut stored = BTreeMap::new();
        stored.insert(AGENTS_ENTRY.to_string(), Value::Object(map));
        assert_eq!(fallback_agents_of(&stored, "a1"), ["a2"]);
        assert!(fallback_agents_of(&stored, "a2").is_empty());
    }
}
