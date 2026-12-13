//! Agents page (plan main.typ L380–383, L430–431, L840–849): agents on the user's machines and
//! runtime sharing, straight through the Multica API with the user's key; nothing is stored in
//! Kubernetes. An agent's env profile is `AGENT_ENV_PROFILE` in its custom env.

use std::collections::{BTreeMap, HashMap};

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use kube::api::ListParams;
use kube::{Api, ResourceExt};
use multica_client::{Client, NewAgent, RuntimeUpdate};
use serde::Deserialize;
use serde_json::json;

use api::{Account, Machine, SYSTEM_NAMESPACE};
use k8s_openapi::api::core::v1::Secret;

use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/agents", get(list).post(create))
        .route("/agents/{id}", post(update))
        .route("/runtimes/{id}/sharing", post(sharing))
}

/// Env var that selects an env profile for an agent's tasks.
pub const PROFILE_VAR: &str = "AGENT_ENV_PROFILE";

#[derive(Deserialize, Default)]
struct WsQuery {
    #[serde(default)]
    ws: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

pub struct RuntimeRow {
    pub id: String,
    pub name: String,
    pub machine: String,
    pub provider: String,
    pub status: String,
    pub visibility: String,
    pub shared_with: String,
    /// Models the provider offers, for the picker next to the model field.
    pub models: Vec<String>,
}

pub struct AgentRow {
    pub id: String,
    pub name: String,
    pub runtime_id: String,
    pub runtime: String,
    pub model: String,
    pub description: String,
    pub profile: String,
    /// Models of the agent's runtime provider.
    pub models: Vec<String>,
}

#[derive(Template)]
#[template(path = "agents.html")]
struct AgentsPage {
    csrf: Option<String>,
    user: Session,
    workspaces: Vec<(String, String)>,
    ws: String,
    runtimes: Vec<RuntimeRow>,
    agents: Vec<AgentRow>,
    env_profiles: Vec<String>,
    /// Union over all runtimes, for the "new agent" form (the runtime is picked in the same form).
    model_options: Vec<String>,
    error: Option<String>,
}

async fn account(st: &AppState, user: &Session) -> Result<Result<Account, Response>, AppError> {
    Ok(st
        .0
        .account_of(user)
        .await?
        .ok_or_else(|| Redirect::to("/account").into_response()))
}

/// Multica client with the account's own key (from its key Secret in fleet-system).
async fn client(st: &AppState, a: &Account) -> Result<Client, AppError> {
    let r = &a.spec.multica.key_secret_ref;
    if r.namespace != SYSTEM_NAMESPACE {
        return Err(AppError(
            StatusCode::CONFLICT,
            "account key is misconfigured".into(),
        ));
    }
    let key = Api::<Secret>::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
        .get_opt(&r.name)
        .await
        .map_err(AppError::kube)?
        .and_then(|s| s.data)
        .and_then(|d| d.get(crate::account::KEY_FIELD).cloned())
        .map(|b| String::from_utf8_lossy(&b.0).into_owned())
        .ok_or_else(|| {
            AppError(
                StatusCode::CONFLICT,
                "Your Multica key is missing; link it again on the account page.".into(),
            )
        })?;
    Ok(Client::with_http(
        st.0.http.clone(),
        &st.0.config.multica_server_url,
        key,
    ))
}

fn multica_err(server: &str, e: multica_client::Error) -> AppError {
    tracing::warn!(error = %e, %server, "multica API");
    let msg = match e.status().map(|s| s.as_u16()) {
        Some(401 | 403) => "Multica refused your key; replace it on the account page.".to_string(),
        _ => crate::multica_unreachable(server, &e),
    };
    AppError(StatusCode::BAD_GATEWAY, msg)
}

/// Runtime id → machine name, from the machines' status.
async fn fleet_runtimes(st: &AppState, a: &Account) -> Result<HashMap<String, String>, AppError> {
    let ns = api::account_namespace(&a.name_any());
    Ok(Api::<Machine>::namespaced(st.0.kube.clone(), &ns)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items
        .iter()
        .flat_map(|m| {
            let name = m.name_any();
            m.status
                .iter()
                .flat_map(|s| s.runtimes.clone())
                .map(move |r| (r.id, name.clone()))
        })
        .collect())
}

async fn list(
    State(st): State<AppState>,
    User(user): User,
    Query(q): Query<WsQuery>,
) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let c = client(&st, &a).await?;
    let workspaces = c
        .workspaces()
        .await
        .map_err(|e| multica_err(&st.0.config.multica_server_url, e))?;
    let Some(ws) =
        q.ws.filter(|w| workspaces.iter().any(|x| &x.id == w))
            .or_else(|| workspaces.first().map(|w| w.id.clone()))
    else {
        return Err(AppError(
            StatusCode::NOT_FOUND,
            "You are not a member of any Multica workspace.".into(),
        ));
    };
    let machines = fleet_runtimes(&st, &a).await?;
    let runtimes = c
        .my_runtimes(&ws)
        .await
        .map_err(|e| multica_err(&st.0.config.multica_server_url, e))?;
    let names: HashMap<String, String> = runtimes
        .iter()
        .map(|r| {
            (
                r.id.clone(),
                r.custom_name.clone().unwrap_or_else(|| r.name.clone()),
            )
        })
        .collect();
    let mut agents: Vec<AgentRow> = vec![];
    for ag in c
        .agents(&ws)
        .await
        .map_err(|e| multica_err(&st.0.config.multica_server_url, e))?
    {
        if !machines.contains_key(&ag.runtime_id) {
            continue; // only agents on this account's machines
        }
        let profile = c
            .agent_env(&ws, &ag.id)
            .await
            .ok()
            .and_then(|e| e.get(PROFILE_VAR).cloned())
            .unwrap_or_default();
        let provider = runtimes
            .iter()
            .find(|r| r.id == ag.runtime_id)
            .map(|r| r.provider.clone())
            .unwrap_or_default();
        agents.push(AgentRow {
            models: crate::models::for_provider(&st.0.models, &provider).to_vec(),
            runtime: names.get(&ag.runtime_id).cloned().unwrap_or_default(),
            id: ag.id,
            name: ag.name,
            runtime_id: ag.runtime_id,
            model: ag.model,
            description: ag.description,
            profile,
        });
    }
    let env_profiles = {
        let s = Api::<Secret>::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
            .get_opt(&crate::secrets::env_profiles_secret_name(&a.name_any()))
            .await
            .map_err(AppError::kube)?;
        crate::secrets::profiles_of(s.as_ref())
            .into_keys()
            .collect()
    };
    let providers: Vec<String> = runtimes.iter().map(|r| r.provider.clone()).collect();
    let model_options = crate::models::union(&st.0.models, &providers);
    Ok(page(AgentsPage {
        csrf: Some(user.csrf.clone()),
        user,
        workspaces: workspaces
            .iter()
            .map(|w| (w.id.clone(), w.name.clone()))
            .collect(),
        runtimes: runtimes
            .into_iter()
            .filter(|r| machines.contains_key(&r.id))
            .map(|r| RuntimeRow {
                machine: machines.get(&r.id).cloned().unwrap_or_default(),
                models: crate::models::for_provider(&st.0.models, &r.provider).to_vec(),
                name: r.custom_name.unwrap_or(r.name),
                id: r.id,
                provider: r.provider,
                status: r.status,
                visibility: r.visibility,
                shared_with: r.shared_with.join(", "),
            })
            .collect(),
        ws,
        agents,
        env_profiles,
        model_options,
        error: q.error,
    })?
    .into_response())
}

#[derive(Deserialize)]
struct AgentForm {
    csrf: String,
    ws: String,
    name: String,
    runtime_id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    instructions: String,
    #[serde(default)]
    env_profile: String,
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

fn back(ws: &str, error: Option<&str>) -> Response {
    let mut url = format!("/agents?ws={}", urlencode(ws));
    if let Some(e) = error {
        url.push_str(&format!("&error={}", urlencode(e)));
    }
    Redirect::to(&url).into_response()
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Checks that the runtime belongs to one of the account's machines.
async fn own_runtime(st: &AppState, a: &Account, id: &str) -> Result<bool, AppError> {
    Ok(fleet_runtimes(st, a).await?.contains_key(id))
}

async fn create(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<AgentForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    if f.name.trim().is_empty() {
        return Ok(back(&f.ws, Some("Name the agent.")));
    }
    if !own_runtime(&st, &a, &f.runtime_id).await? {
        return Ok(back(&f.ws, Some("Pick a runtime of one of your machines.")));
    }
    let c = client(&st, &a).await?;
    let mut env = BTreeMap::new();
    if !f.env_profile.trim().is_empty() {
        env.insert(PROFILE_VAR.to_string(), f.env_profile.trim().to_string());
    }
    let new = NewAgent {
        name: f.name.trim().into(),
        runtime_id: f.runtime_id.clone(),
        description: f.description.trim().into(),
        instructions: f.instructions.trim().into(),
        model: f.model.trim().into(),
        custom_env: env,
        ..Default::default()
    };
    match c.create_agent(&f.ws, &new).await {
        Ok(ag) => {
            st.0.audit
                .record(crate::audit::Audit::event(
                    &user,
                    "agent.create",
                    &ag.id,
                    &new.name,
                ))
                .await;
            Ok(back(&f.ws, None))
        }
        Err(e) => Ok(back(
            &f.ws,
            Some(&multica_err(&st.0.config.multica_server_url, e).1),
        )),
    }
}

async fn update(
    State(st): State<AppState>,
    User(user): User,
    Path(id): Path<String>,
    Form(f): Form<AgentForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let c = client(&st, &a).await?;
    let fleet = fleet_runtimes(&st, &a).await?;
    // the agent must run on one of this account's machines, before and after
    let current = c
        .agents(&f.ws)
        .await
        .map_err(|e| multica_err(&st.0.config.multica_server_url, e))?
        .into_iter()
        .find(|ag| ag.id == id);
    let Some(current) = current.filter(|ag| fleet.contains_key(&ag.runtime_id)) else {
        return Ok(back(&f.ws, Some("No such agent on your machines.")));
    };
    if !fleet.contains_key(&f.runtime_id) {
        return Ok(back(&f.ws, Some("Pick a runtime of one of your machines.")));
    }
    let patch = json!({
        "name": f.name.trim(),
        "runtime_id": f.runtime_id,
        "model": f.model.trim(),
        "description": f.description.trim(),
    });
    if let Err(e) = c.update_agent(&f.ws, &id, &patch).await {
        return Ok(back(
            &f.ws,
            Some(&multica_err(&st.0.config.multica_server_url, e).1),
        ));
    }
    let mut env = c
        .agent_env(&f.ws, &id)
        .await
        .map_err(|e| multica_err(&st.0.config.multica_server_url, e))?;
    let profile = f.env_profile.trim();
    let changed = if profile.is_empty() {
        env.remove(PROFILE_VAR).is_some()
    } else {
        env.insert(PROFILE_VAR.into(), profile.into()).as_deref() != Some(profile)
    };
    if changed && let Err(e) = c.set_agent_env(&f.ws, &id, &env).await {
        return Ok(back(
            &f.ws,
            Some(&multica_err(&st.0.config.multica_server_url, e).1),
        ));
    }
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "agent.update",
            &id,
            &current.name,
        ))
        .await;
    Ok(back(&f.ws, None))
}

#[derive(Deserialize)]
struct SharingForm {
    csrf: String,
    ws: String,
    visibility: String,
    #[serde(default)]
    shared_with: String,
}

/// Parses the "shared with" field: Multica user ids, separated by commas or spaces.
pub fn parse_ids(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s
        .split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect();
    v.sort();
    v.dedup();
    v
}

async fn sharing(
    State(st): State<AppState>,
    User(user): User,
    Path(id): Path<String>,
    Form(f): Form<SharingForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    if !own_runtime(&st, &a, &id).await? {
        return Ok(back(&f.ws, Some("Not a runtime of your machines.")));
    }
    if !["private", "public"].contains(&f.visibility.as_str()) {
        return Ok(back(&f.ws, Some("Unknown visibility.")));
    }
    let ids = parse_ids(&f.shared_with);
    if ids
        .iter()
        .any(|i| i.len() > 64 || !i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return Ok(back(
            &f.ws,
            Some("Shared with: Multica user ids, separated by commas."),
        ));
    }
    let c = client(&st, &a).await?;
    let upd = RuntimeUpdate {
        visibility: Some(f.visibility.clone()),
        shared_with: Some(ids.clone()),
        ..Default::default()
    };
    if let Err(e) = c.update_runtime(&f.ws, &id, &upd).await {
        return Ok(back(
            &f.ws,
            Some(&multica_err(&st.0.config.multica_server_url, e).1),
        ));
    }
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "runtime.sharing",
            &id,
            format!("{} {}", f.visibility, ids.join(",")),
        ))
        .await;
    Ok(back(&f.ws, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_urls() {
        assert_eq!(parse_ids(" b, a  a\nc,"), ["a", "b", "c"]);
        assert_eq!(urlencode("a b&c"), "a%20b%26c");
    }
}
