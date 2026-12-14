//! Agent profiles (`/agent-profiles`): named sets of environment variables (tokens, API keys,
//! settings) and MCP servers, applied to an agent's tasks. An agent picks none, one or several of
//! them on the Agents page (`AGENT_ENV_PROFILE=a,b` in its custom env); the machine image applies
//! them per task. They replace the former "Agent environments" and "Tokens & API keys" pages.
//!
//! Storage: one Secret `envp-<account>` in `fleet-system` (the portal's only Secret namespace), one
//! key `<profile>.json` per profile: `{"description", "vars", "mcpServers": [names]}`. The
//! controller copies it into `fleet-<account>` as `env-profiles` and resolves the MCP server names
//! from the `McpServer` resources the account may use (`api::mcp`). Variable values are
//! write-only in the UI. MCP servers cannot be configured here, only picked.
//!
//! Legacy token sets (`tok-<account>-<name>`, formerly attached to machines) are listed so they can
//! be moved into a profile.

use std::collections::BTreeMap;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::Secret;
use kube::api::{DeleteParams, ListParams, ObjectMeta, Patch, PatchParams};
use kube::{Api, ResourceExt};
use serde::Deserialize;
use serde_json::{Value, json};

use api::mcp::PROFILE_REFS;
use api::{
    ACCOUNT_LABEL, Account, COPY_AS_ANNOTATION, COPY_LABEL, ENV_PROFILES_SECRET, McpServer,
    SYSTEM_NAMESPACE,
};

use crate::account::MANAGER;
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/agent-profiles", get(profiles_page).post(profile_save))
        .route("/agent-profiles/{name}/delete", post(profile_delete))
        .route("/agent-profiles/claude-token", post(claude_token))
        .route("/agent-profiles/import/{set}", post(import_token_set))
        // the two pages this one replaces
        .route(
            "/agent-envs",
            get(|| async { Redirect::to("/agent-profiles") }),
        )
        .route("/tokens", get(|| async { Redirect::to("/agent-profiles") }))
}

/// Profile the "Claude subscription token" form writes.
pub const CLAUDE_PROFILE: &str = "claude";
/// Variable Claude Code reads a `claude setup-token` token from.
pub const CLAUDE_TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";

// ------------------------------------------------------------------ pure parts

/// Profile name: short DNS label.
pub fn valid_name(n: &str) -> bool {
    (1..=30).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && !n.ends_with('-')
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_var(k: &str) -> bool {
    (1..=128).contains(&k.len())
        && k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Variables the machine and the profile chain set themselves (`agent_profiles.RESERVED` in the
/// machine image); a profile must not replace them.
pub fn reserved_var(k: &str) -> bool {
    [
        "MULTICA_",
        "FLEET_",
        "AGENT_ENV_PROFILE",
        "ENV_PROFILE_NEXT_",
        "AGENT_SANDBOX_",
        "WEBUI_AUTH",
    ]
    .iter()
    .any(|p| k.starts_with(p))
        || [
            "HOME",
            "PATH",
            "PWD",
            "OLDPWD",
            "SHLVL",
            "USER",
            "DIND_MODE",
            "AGENT_PROFILES_DIR",
            "COLD_RESUME_NEXT",
            "LD_PRELOAD",
            "LD_AUDIT",
        ]
        .contains(&k)
}

/// `KEY=value` lines. A bare `KEY` keeps its current value (values are not shown again).
pub fn parse_vars(
    text: &str,
    current: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.to_string())),
            None => (line, None),
        };
        if !valid_var(k) {
            return Err(format!("Line {}: {k:?} is not a variable name.", i + 1));
        }
        if reserved_var(k) {
            return Err(format!("Line {}: {k} is set by the machine itself.", i + 1));
        }
        let v = match v {
            Some(v) => v,
            None => current
                .get(k)
                .cloned()
                .ok_or_else(|| format!("Line {}: {k} has no value yet; write {k}=value.", i + 1))?,
        };
        if v.len() > 16 * 1024 || v.contains('\0') {
            return Err(format!("Line {}: value of {k} is too long.", i + 1));
        }
        out.insert(k.to_string(), v);
    }
    if out.len() > 200 {
        return Err("At most 200 variables per profile.".into());
    }
    Ok(out)
}

pub fn token_secret_name(account: &str, name: &str) -> String {
    format!("tok-{account}-{name}")
}

pub fn env_profiles_secret_name(account: &str) -> String {
    format!("envp-{account}")
}

pub fn env_profiles_secret(account: &str, profiles: &BTreeMap<String, Value>) -> Secret {
    Secret {
        metadata: ObjectMeta {
            name: Some(env_profiles_secret_name(account)),
            namespace: Some(SYSTEM_NAMESPACE.into()),
            labels: Some(BTreeMap::from([
                (ACCOUNT_LABEL.into(), account.into()),
                (COPY_LABEL.into(), "true".into()),
                (
                    "fleet.niki-on-github.github.io/kind".into(),
                    "env-profiles".into(),
                ),
                ("app.kubernetes.io/managed-by".into(), MANAGER.into()),
            ])),
            annotations: Some(BTreeMap::from([(
                COPY_AS_ANNOTATION.into(),
                ENV_PROFILES_SECRET.into(),
            )])),
            ..Default::default()
        },
        type_: Some("Opaque".into()),
        data: Some(
            profiles
                .iter()
                .map(|(n, p)| (format!("{n}.json"), ByteString(p.to_string().into_bytes())))
                .collect(),
        ),
        ..Default::default()
    }
}

pub(crate) fn secret_strings(s: &Secret) -> BTreeMap<String, String> {
    s.data
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, String::from_utf8_lossy(&v.0).into_owned()))
        .collect()
}

/// Profiles stored in the agent profiles Secret.
pub fn profiles_of(s: Option<&Secret>) -> BTreeMap<String, Value> {
    s.map(secret_strings)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| {
            let name = k.strip_suffix(".json")?.to_string();
            Some((name, serde_json::from_str(&v).ok()?))
        })
        .collect()
}

/// Variables of a stored profile.
pub fn vars_of(p: &Value) -> BTreeMap<String, String> {
    p["vars"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// MCP server names of a stored profile.
pub fn mcp_of(p: &Value) -> Vec<String> {
    p[PROFILE_REFS]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn profile_value(description: &str, vars: &BTreeMap<String, String>, mcp: &[String]) -> Value {
    json!({"description": description.trim(), "vars": vars, PROFILE_REFS: mcp})
}

/// A `claude setup-token` token (`sk-ant-…`); whitespace from copying out of a terminal (line
/// wraps) and a `CLAUDE_CODE_OAUTH_TOKEN=` prefix are removed.
pub fn clean_claude_token(raw: &str) -> Option<String> {
    let t: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let t = t
        .strip_prefix(&format!("{CLAUDE_TOKEN_VAR}="))
        .unwrap_or(&t)
        .to_string();
    (t.starts_with("sk-ant-")
        && (20..=512).contains(&t.len())
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then_some(t)
}

/// Merges `extra` into a profile's variables; a variable both set to different values is a
/// conflict (returned by name).
pub fn merge_vars(
    into: &mut BTreeMap<String, String>,
    extra: &BTreeMap<String, String>,
) -> Result<(), Vec<String>> {
    let clash: Vec<String> = extra
        .iter()
        .filter(|(k, v)| into.get(*k).is_some_and(|cur| cur != *v))
        .map(|(k, _)| k.clone())
        .collect();
    if !clash.is_empty() {
        return Err(clash);
    }
    into.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    Ok(())
}

// ------------------------------------------------------------------ MCP servers

/// An MCP server as users see it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpView {
    pub name: String,
    pub description: String,
    pub kind: String,
    /// `${VAR}` the agent's profiles must provide.
    pub needs: Vec<String>,
    /// Restricted to groups (shown to admins).
    pub groups: Vec<String>,
    /// `Err(reason)` for admins; users only see valid ones.
    pub valid: Result<(), String>,
}

pub fn mcp_view(s: &McpServer) -> McpView {
    let name = s.name_any();
    McpView {
        valid: api::mcp::validate(&name, &s.spec),
        description: s.spec.description.clone(),
        kind: api::mcp::kind(&s.spec).to_string(),
        needs: api::mcp::placeholders(&s.spec),
        groups: s.spec.groups.clone(),
        name,
    }
}

/// All `McpServer`s in `fleet-system` (sorted).
pub async fn all_mcp(st: &AppState) -> Result<Vec<McpServer>, AppError> {
    let mut items = Api::<McpServer>::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    items.sort_by_key(|s| s.name_any());
    Ok(items)
}

/// The MCP servers this login may pick: in one of its groups, and valid.
pub fn visible_mcp(all: &[McpServer], groups: &[String]) -> Vec<McpView> {
    all.iter()
        .filter(|s| api::mcp::allowed(&s.spec, groups))
        .map(mcp_view)
        .filter(|v| v.valid.is_ok())
        .collect()
}

// ------------------------------------------------------------------ handlers

async fn account(st: &AppState, user: &Session) -> Result<Result<Account, Response>, AppError> {
    Ok(st
        .0
        .account_of(user)
        .await?
        .ok_or_else(|| Redirect::to("/account").into_response()))
}

pub(crate) fn api_(st: &AppState) -> Api<Secret> {
    Api::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
}

pub(crate) fn ssa() -> PatchParams {
    PatchParams::apply(MANAGER).force()
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

/// Legacy token sets of the account: (name, variable names).
pub async fn token_sets(
    st: &AppState,
    account: &str,
) -> Result<Vec<(String, Vec<String>)>, AppError> {
    let list = api_(st)
        .list(&ListParams::default().labels(&format!(
            "{ACCOUNT_LABEL}={account},fleet.niki-on-github.github.io/kind=token"
        )))
        .await
        .map_err(AppError::kube)?;
    let prefix = format!("tok-{account}-");
    let mut out: Vec<_> = list
        .items
        .iter()
        .filter_map(|s| {
            let name = s.name_any().strip_prefix(&prefix)?.to_string();
            Some((
                name,
                s.data.clone().unwrap_or_default().into_keys().collect(),
            ))
        })
        .collect();
    out.sort();
    Ok(out)
}

pub async fn load_profiles(st: &AppState, acc: &str) -> Result<BTreeMap<String, Value>, AppError> {
    let s = api_(st)
        .get_opt(&env_profiles_secret_name(acc))
        .await
        .map_err(AppError::kube)?;
    Ok(profiles_of(s.as_ref()))
}

async fn save_profiles(
    st: &AppState,
    acc: &str,
    profiles: &BTreeMap<String, Value>,
) -> Result<(), AppError> {
    let api = api_(st);
    if profiles.is_empty() {
        match api
            .delete(&env_profiles_secret_name(acc), &DeleteParams::default())
            .await
        {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
            Err(e) => Err(AppError::kube(e)),
        }
    } else {
        api.patch(
            &env_profiles_secret_name(acc),
            &ssa(),
            &Patch::Apply(&env_profiles_secret(acc, profiles)),
        )
        .await
        .map(|_| ())
        .map_err(AppError::kube)
    }
}

/// One profile on the page.
#[derive(Clone, Debug, Default)]
pub struct ProfileView {
    pub name: String,
    pub description: String,
    pub var_names: Vec<String>,
    /// Textarea content: one `KEY` per line (values are write-only).
    pub vars_text: String,
    pub mcp: Vec<String>,
    /// MCP servers this profile names that the user can no longer use.
    pub mcp_gone: Vec<String>,
    /// Variables the profile's MCP servers need that it does not set itself.
    pub mcp_needs: Vec<String>,
}

impl ProfileView {
    pub fn has_mcp(&self, name: &str) -> bool {
        self.mcp.iter().any(|m| m == name)
    }
}

fn view(name: &str, p: &Value, visible: &[McpView]) -> ProfileView {
    let vars = vars_of(p);
    let mcp = mcp_of(p);
    let mut needs: Vec<String> = visible
        .iter()
        .filter(|v| mcp.contains(&v.name))
        .flat_map(|v| v.needs.clone())
        .filter(|n| !vars.contains_key(n))
        .collect();
    needs.sort();
    needs.dedup();
    ProfileView {
        name: name.into(),
        description: p["description"].as_str().unwrap_or_default().into(),
        vars_text: vars.keys().cloned().collect::<Vec<_>>().join("\n"),
        var_names: vars.keys().cloned().collect(),
        mcp_gone: mcp
            .iter()
            .filter(|m| !visible.iter().any(|v| &v.name == *m))
            .cloned()
            .collect(),
        mcp,
        mcp_needs: needs,
    }
}

#[derive(Template)]
#[template(path = "agent_profiles.html")]
struct ProfilesPage {
    csrf: Option<String>,
    user: Session,
    profiles: Vec<ProfileView>,
    mcp: Vec<McpView>,
    token_sets: Vec<(String, Vec<String>)>,
    /// The form to show again after an error (its dialog opens on load).
    form: ProfileView,
    /// `true`: the failed form edited an existing profile.
    editing: bool,
    error: Option<String>,
    notice: Option<String>,
}

struct Shown {
    form: ProfileView,
    editing: bool,
    error: Option<String>,
    notice: Option<String>,
}

async fn render(
    st: &AppState,
    user: Session,
    a: &Account,
    shown: Shown,
) -> Result<Response, AppError> {
    let status = if shown.error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let acc = a.name_any();
    let mcp = visible_mcp(&all_mcp(st).await?, &user.groups);
    let profiles = load_profiles(st, &acc)
        .await?
        .iter()
        .map(|(n, p)| view(n, p, &mcp))
        .collect();
    Ok((
        status,
        page(ProfilesPage {
            csrf: Some(user.csrf.clone()),
            token_sets: token_sets(st, &acc).await?,
            user,
            profiles,
            mcp,
            form: shown.form,
            editing: shown.editing,
            error: shown.error,
            notice: shown.notice,
        })?,
    )
        .into_response())
}

fn plain() -> Shown {
    Shown {
        form: ProfileView::default(),
        editing: false,
        error: None,
        notice: None,
    }
}

async fn profiles_page(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    render(&st, user, &a, plain()).await
}

#[derive(Deserialize)]
struct ProfileForm {
    csrf: String,
    name: String,
    /// Set when an existing profile is edited (its name cannot change).
    #[serde(default)]
    editing: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    vars: String,
    /// Checkboxes `mcp:<server>`.
    #[serde(flatten)]
    extra: BTreeMap<String, String>,
}

async fn profile_save(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<ProfileForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let acc = a.name_any();
    let name = f.name.trim().to_string();
    let editing = !f.editing.is_empty();
    let chosen: Vec<String> = f
        .extra
        .keys()
        .filter_map(|k| k.strip_prefix("mcp:"))
        .map(String::from)
        .collect();
    let mut profiles = load_profiles(&st, &acc).await?;
    let current = profiles.get(&name).map(vars_of).unwrap_or_default();
    let visible = visible_mcp(&all_mcp(&st).await?, &user.groups);
    let result = if !valid_name(&name) {
        Err("Name: lowercase letters, digits and -, at most 30.".to_string())
    } else if !editing && profiles.contains_key(&name) {
        Err(format!(
            "A profile named {name} exists already; edit it instead."
        ))
    } else if let Some(bad) = chosen
        .iter()
        .find(|c| !visible.iter().any(|v| &v.name == *c))
    {
        Err(format!("MCP server {bad} is not available to you."))
    } else {
        parse_vars(&f.vars, &current)
    };
    let vars = match result {
        Ok(v) => v,
        Err(e) => {
            let form = ProfileView {
                name: f.name.clone(),
                description: f.description.clone(),
                vars_text: f.vars.clone(),
                mcp: chosen,
                ..Default::default()
            };
            let shown = Shown {
                form,
                editing,
                error: Some(e),
                notice: None,
            };
            return render(&st, user, &a, shown).await;
        }
    };
    profiles.insert(name.clone(), profile_value(&f.description, &vars, &chosen));
    save_profiles(&st, &acc, &profiles).await?;
    let keys: Vec<_> = vars.keys().cloned().collect();
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "agent-profile.save",
            &format!("{acc}/{name}"),
            format!("vars {} mcp {}", keys.join(","), chosen.join(",")),
        ))
        .await;
    Ok(Redirect::to("/agent-profiles").into_response())
}

#[derive(Deserialize)]
struct CsrfOnly {
    csrf: String,
}

async fn profile_delete(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let acc = a.name_any();
    let mut profiles = load_profiles(&st, &acc).await?;
    if profiles.remove(&name).is_some() {
        save_profiles(&st, &acc, &profiles).await?;
        st.0.audit
            .record(crate::audit::Audit::event(
                &user,
                "agent-profile.delete",
                &format!("{acc}/{name}"),
                "",
            ))
            .await;
    }
    Ok(Redirect::to("/agent-profiles").into_response())
}

#[derive(Deserialize)]
struct ClaudeTokenForm {
    csrf: String,
    token: String,
}

/// `claude setup-token` only prints a token: store it in agent profile `claude`
/// (`CLAUDE_CODE_OAUTH_TOKEN`, other variables kept). Agents use it once they pick the profile.
async fn claude_token(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<ClaudeTokenForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let Some(token) = clean_claude_token(&f.token) else {
        let shown = Shown {
            error: Some(
                "That is not a Claude token: paste the sk-ant-… value that `claude setup-token` printed."
                    .into(),
            ),
            ..plain()
        };
        return render(&st, user, &a, shown).await;
    };
    let acc = a.name_any();
    let mut profiles = load_profiles(&st, &acc).await?;
    let existing = profiles.get(CLAUDE_PROFILE).cloned();
    let mut vars = existing.as_ref().map(vars_of).unwrap_or_default();
    vars.insert(CLAUDE_TOKEN_VAR.into(), token);
    let description = existing
        .as_ref()
        .and_then(|p| p["description"].as_str().map(String::from))
        .unwrap_or_else(|| "Claude subscription token".into());
    let mcp = existing.as_ref().map(mcp_of).unwrap_or_default();
    profiles.insert(
        CLAUDE_PROFILE.into(),
        profile_value(&description, &vars, &mcp),
    );
    save_profiles(&st, &acc, &profiles).await?;
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "agent-profile.save",
            &format!("{acc}/{CLAUDE_PROFILE}"),
            CLAUDE_TOKEN_VAR,
        ))
        .await;
    let shown = Shown {
        notice: Some(
            "Claude token saved in agent profile \"claude\". Pick that profile for your Claude agents on the Agents page; running machines see the change within about a minute."
                .into(),
        ),
        ..plain()
    };
    render(&st, user, &a, shown).await
}

/// Moves a legacy token set into the agent profile of the same name (variables merged; a variable
/// set to different values in both is refused) and deletes the token set.
async fn import_token_set(
    State(st): State<AppState>,
    User(user): User,
    Path(set): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let acc = a.name_any();
    if !valid_name(&set) {
        return Err(AppError(StatusCode::NOT_FOUND, "no such token set".into()));
    }
    let secret_name = token_secret_name(&acc, &set);
    let Some(secret) = api_(&st)
        .get_opt(&secret_name)
        .await
        .map_err(AppError::kube)?
    else {
        return Err(AppError(StatusCode::NOT_FOUND, "no such token set".into()));
    };
    let extra: BTreeMap<String, String> = secret_strings(&secret)
        .into_iter()
        .filter(|(k, _)| valid_var(k) && !reserved_var(k))
        .collect();
    let mut profiles = load_profiles(&st, &acc).await?;
    let existing = profiles.get(&set).cloned();
    let mut vars = existing.as_ref().map(vars_of).unwrap_or_default();
    if let Err(clash) = merge_vars(&mut vars, &extra) {
        let shown = Shown {
            error: Some(format!(
                "Agent profile {set} already sets {} to a different value; change it there first.",
                clash.join(", ")
            )),
            ..plain()
        };
        return render(&st, user, &a, shown).await;
    }
    let description = existing
        .as_ref()
        .and_then(|p| p["description"].as_str().map(String::from))
        .unwrap_or_else(|| format!("from token set {set}"));
    let mcp = existing.as_ref().map(mcp_of).unwrap_or_default();
    profiles.insert(set.clone(), profile_value(&description, &vars, &mcp));
    save_profiles(&st, &acc, &profiles).await?;
    match api_(&st)
        .delete(&secret_name, &DeleteParams::default())
        .await
    {
        Ok(_) => {}
        Err(kube::Error::Api(e)) if e.code == 404 => {}
        Err(e) => return Err(AppError::kube(e)),
    }
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "token.import",
            &format!("{acc}/{set}"),
            extra.keys().cloned().collect::<Vec<_>>().join(","),
        ))
        .await;
    Ok(Redirect::to("/agent-profiles").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vars() {
        let cur = BTreeMap::from([("GH_TOKEN".to_string(), "old".to_string())]);
        let v = parse_vars("# c\nGH_TOKEN\nOPENAI_API_KEY = sk-1=2 \n\n", &cur).unwrap();
        assert_eq!(v["GH_TOKEN"], "old");
        assert_eq!(v["OPENAI_API_KEY"], " sk-1=2");
        assert!(parse_vars("NEW", &cur).unwrap_err().contains("no value"));
        assert!(parse_vars("1X=a", &cur).is_err());
        for reserved in [
            "MULTICA_TOKEN=x",
            "AGENT_ENV_PROFILE=x",
            "PATH=/x",
            "AGENT_SANDBOX_X=1",
        ] {
            assert!(
                parse_vars(reserved, &cur)
                    .unwrap_err()
                    .contains("machine itself"),
                "{reserved}"
            );
        }
    }

    #[test]
    fn secret_and_views() {
        let vars = BTreeMap::from([("GH_TOKEN".to_string(), "t".to_string())]);
        let p = profile_value(" Gitea ", &vars, &["gitea".into(), "gone".into()]);
        assert_eq!(p["description"], "Gitea");
        let all = BTreeMap::from([("gitea".to_string(), p)]);
        let s = env_profiles_secret("alice-1", &all);
        assert_eq!(s.metadata.name.as_deref(), Some("envp-alice-1"));
        assert_eq!(
            s.metadata.annotations.as_ref().unwrap()[COPY_AS_ANNOTATION],
            "env-profiles"
        );
        let back = profiles_of(Some(&s));
        assert_eq!(vars_of(&back["gitea"])["GH_TOKEN"], "t");
        let server = McpServer::new(
            "gitea",
            serde_yaml::from_str("command: g\nenv: {T: '${GITEA_TOKEN}', U: '${GH_TOKEN}'}")
                .unwrap(),
        );
        let visible = visible_mcp(&[server], &[]);
        let v = view("gitea", &back["gitea"], &visible);
        assert_eq!(v.vars_text, "GH_TOKEN"); // names only
        assert_eq!(v.mcp_gone, ["gone"]);
        assert_eq!(v.mcp_needs, ["GITEA_TOKEN"]);
    }

    #[test]
    fn visibility_by_group() {
        let s = |n: &str, y: &str| McpServer::new(n, serde_yaml::from_str(y).unwrap());
        let all = [
            s("open", "url: https://x"),
            s("dev", "command: d\ngroups: [dev]"),
            s("broken", "args: [x]"),
        ];
        let names = |g: &[String]| -> Vec<String> {
            visible_mcp(&all, g).into_iter().map(|v| v.name).collect()
        };
        assert_eq!(names(&[]), ["open"]);
        assert_eq!(names(&["dev".into()]), ["open", "dev"]);
    }

    #[test]
    fn claude_tokens_and_merging() {
        let t = "sk-ant-oat01-AbC_d-0123456789xyz";
        assert_eq!(clean_claude_token(t).as_deref(), Some(t));
        let wrapped = "CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-AbC_d-01234\n56789xyz  ";
        assert_eq!(clean_claude_token(wrapped).as_deref(), Some(t));
        assert_eq!(clean_claude_token("ghp_123456789012345678901234"), None);
        assert_eq!(clean_claude_token("sk-ant-oat01-a;rm -rf"), None);
        let mut into = BTreeMap::from([("A".to_string(), "1".to_string())]);
        let same = BTreeMap::from([("A".to_string(), "1".to_string()), ("B".into(), "2".into())]);
        assert!(merge_vars(&mut into, &same).is_ok());
        assert_eq!(into.len(), 2);
        let other = BTreeMap::from([("A".to_string(), "x".to_string())]);
        assert_eq!(merge_vars(&mut into, &other).unwrap_err(), ["A"]);
    }
}
