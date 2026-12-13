//! Admin page (plan main.typ L433, L516–526): every account (limits, shell on/off), every machine
//! (status, pause, resume, delete), audit log. Admins get no shells or logins in other users'
//! machines: the terminal only ever opens machines of the admin's own account.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, ResourceExt};
use serde::Deserialize;
use serde_json::{Value, json};

use api::{Account, Machine};

use crate::audit::{Audit, Event};
use crate::machines::Row;
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin", get(overview))
        .route("/admin/accounts/{name}", post(account_settings))
        .route("/admin/machines/{ns}/{name}/{action}", post(machine_action))
}

pub struct AccountRow {
    pub name: String,
    pub email: String,
    pub machines: usize,
    pub max_machines: String,
    pub shell: String,
    pub ready: String,
}

pub struct MachineRow {
    pub namespace: String,
    pub account: String,
    pub row: Row,
}

#[derive(Template)]
#[template(path = "admin.html")]
struct AdminPage {
    csrf: Option<String>,
    user: Session,
    accounts: Vec<AccountRow>,
    machines: Vec<MachineRow>,
    events: Vec<Event>,
    default_max: u32,
    shell_users: bool,
}

fn require_admin(user: &Session) -> Result<(), AppError> {
    if user.admin {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "admins only".into()))
    }
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

fn shell_label(a: &Account) -> String {
    match a.spec.shell.as_ref().and_then(|s| s.enabled) {
        Some(true) => "on".into(),
        Some(false) => "off".into(),
        None => "default".into(),
    }
}

async fn overview(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    require_admin(&user)?;
    let kube = &st.0.kube;
    let mut accounts = Api::<Account>::all(kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    accounts.sort_by_key(|a| a.name_any());
    let mut machines = Api::<Machine>::all(kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    machines.sort_by_key(|m| (m.namespace().unwrap_or_default(), m.name_any()));
    let account_rows = accounts
        .iter()
        .map(|a| {
            let ns = api::account_namespace(&a.name_any());
            AccountRow {
                name: a.name_any(),
                email: a.spec.owner.email.clone().unwrap_or_default(),
                machines: machines
                    .iter()
                    .filter(|m| m.namespace().as_deref() == Some(ns.as_str()))
                    .count(),
                max_machines: a
                    .spec
                    .limits
                    .as_ref()
                    .and_then(|l| l.max_machines)
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
                shell: shell_label(a),
                ready: a
                    .status
                    .as_ref()
                    .and_then(|s| s.conditions.iter().find(|c| c.type_ == "Ready"))
                    .map(|c| c.reason.clone().unwrap_or_else(|| c.status.clone()))
                    .unwrap_or_default(),
            }
        })
        .collect();
    let machine_rows = machines
        .iter()
        .map(|m| {
            let ns = m.namespace().unwrap_or_default();
            MachineRow {
                account: ns.strip_prefix("fleet-").unwrap_or(&ns).to_string(),
                namespace: ns,
                row: crate::machines::row(m, &st.0.config),
            }
        })
        .collect();
    let events = st.0.audit.recent(200).await;
    Ok(page(AdminPage {
        csrf: Some(user.csrf.clone()),
        user,
        accounts: account_rows,
        machines: machine_rows,
        events,
        default_max: st.0.config.default_max_machines_per_user,
        shell_users: st.0.config.shell_users,
    })?
    .into_response())
}

#[derive(Deserialize)]
struct AccountForm {
    csrf: String,
    #[serde(default)]
    max_machines: String,
    #[serde(default)]
    shell: String,
}

/// Merge patch of the admin-owned fields (`limits`, `shell`); `null` = installation default.
pub fn admin_patch(max_machines: &str, shell: &str) -> Result<Value, String> {
    let max: Value = match max_machines.trim() {
        "" => Value::Null,
        v => match v.parse::<u32>() {
            Ok(n) if n <= 100 => json!(n),
            _ => return Err("Machine limit: a number from 0 to 100, or empty.".into()),
        },
    };
    let shell: Value = match shell {
        "" | "default" => Value::Null,
        "on" => json!(true),
        "off" => json!(false),
        _ => return Err("Unknown shell setting.".into()),
    };
    Ok(json!({"spec": {"limits": {"maxMachines": max}, "shell": {"enabled": shell}}}))
}

async fn account_settings(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<AccountForm>,
) -> Result<Response, AppError> {
    require_admin(&user)?;
    csrf_check(&user, &f.csrf)?;
    let patch = admin_patch(&f.max_machines, &f.shell)
        .map_err(|e| AppError(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    Api::<Account>::all(st.0.kube.clone())
        .patch(&name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .map_err(AppError::kube)?;
    st.0.audit
        .record(Audit::event(
            &user,
            "admin.account",
            &name,
            format!("maxMachines={} shell={}", f.max_machines.trim(), f.shell),
        ))
        .await;
    Ok(Redirect::to("/admin").into_response())
}

#[derive(Deserialize)]
struct CsrfOnly {
    csrf: String,
}

async fn machine_action(
    State(st): State<AppState>,
    User(user): User,
    Path((ns, name, action)): Path<(String, String, String)>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    require_admin(&user)?;
    csrf_check(&user, &f.csrf)?;
    if !ns.starts_with("fleet-") || ns == api::SYSTEM_NAMESPACE {
        return Err(AppError(
            StatusCode::BAD_REQUEST,
            "not a fleet namespace".into(),
        ));
    }
    let api = Api::<Machine>::namespaced(st.0.kube.clone(), &ns);
    let res = match action.as_str() {
        "pause" | "resume" => api
            .patch(
                &name,
                &PatchParams::default(),
                &Patch::Merge(json!({"spec": {"paused": action == "pause"}})),
            )
            .await
            .map(|_| ()),
        "delete" => api
            .delete(&name, &DeleteParams::default())
            .await
            .map(|_| ()),
        _ => return Err(AppError(StatusCode::NOT_FOUND, "unknown action".into())),
    };
    res.map_err(AppError::kube)?;
    st.0.audit
        .record(Audit::event(
            &user,
            &format!("admin.machine.{action}"),
            &format!("{ns}/{name}"),
            "",
        ))
        .await;
    Ok(Redirect::to("/admin").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches() {
        assert_eq!(
            admin_patch("5", "on").unwrap(),
            json!({"spec": {"limits": {"maxMachines": 5}, "shell": {"enabled": true}}})
        );
        assert_eq!(
            admin_patch("", "default").unwrap(),
            json!({"spec": {"limits": {"maxMachines": null}, "shell": {"enabled": null}}})
        );
        assert!(admin_patch("x", "on").is_err());
        assert!(admin_patch("1", "maybe").is_err());
    }
}
