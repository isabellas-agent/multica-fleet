//! Tokens / API keys and agent environments ("env profiles" in the machine image; plan main.typ
//! L385–391, L452–470).
//!
//! Both are Secrets in `fleet-system` (the portal's only Secret namespace), marked for the
//! controller to copy into `fleet-<account>`:
//! - token set `<name>` → `tok-<account>-<name>`, copied as `token-<name>`; machines pick it in
//!   their form (`envFrom`). Values are write-only in the UI.
//! - env profiles → `envp-<account>`, copied as `env-profiles` (mounted into every machine), one key
//!   `<profile>.json` per profile: `{"description", "vars", "mcp"}`.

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

use api::{
    ACCOUNT_LABEL, Account, COPY_AS_ANNOTATION, COPY_LABEL, ENV_PROFILES_SECRET, SYSTEM_NAMESPACE,
};

use crate::account::MANAGER;
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/tokens", get(tokens_page).post(token_save))
        .route("/tokens/{name}/delete", post(token_delete))
        .route("/agent-envs", get(profiles_page).post(profile_save))
        .route("/agent-envs/{name}/delete", post(profile_delete))
}

// ------------------------------------------------------------------ pure parts

/// Token set / env profile name: short DNS label.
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

/// Variables the machine sets itself; a token must not replace them.
fn reserved_var(k: &str) -> bool {
    k.starts_with("MULTICA_")
        || k.starts_with("FLEET_")
        || ["HOME", "PATH", "USER", "DIND_MODE", "AGENT_SANDBOX"].contains(&k)
}

/// `KEY=value` lines. A bare `KEY` keeps its current value (values are not shown again).
pub fn parse_vars(
    text: &str,
    current: &BTreeMap<String, String>,
    check_reserved: bool,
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
        if check_reserved && reserved_var(k) {
            return Err(format!("Line {}: {k} is set by the machine itself.", i + 1));
        }
        let v = match v {
            Some(v) => v,
            None => current
                .get(k)
                .cloned()
                .ok_or_else(|| format!("Line {}: {k} has no value yet; write {k}=value.", i + 1))?,
        };
        if v.len() > 16 * 1024 {
            return Err(format!("Line {}: value of {k} is too long.", i + 1));
        }
        out.insert(k.to_string(), v);
    }
    Ok(out)
}

pub fn token_secret_name(account: &str, name: &str) -> String {
    format!("tok-{account}-{name}")
}

pub fn token_copy_name(name: &str) -> String {
    format!("token-{name}")
}

fn copy_meta(account: &str, name: String, copy_as: &str, kind: &str) -> ObjectMeta {
    ObjectMeta {
        name: Some(name),
        namespace: Some(SYSTEM_NAMESPACE.into()),
        labels: Some(BTreeMap::from([
            (ACCOUNT_LABEL.into(), account.into()),
            (COPY_LABEL.into(), "true".into()),
            ("fleet.niki-on-github.github.io/kind".into(), kind.into()),
            ("app.kubernetes.io/managed-by".into(), MANAGER.into()),
        ])),
        annotations: Some(BTreeMap::from([(
            COPY_AS_ANNOTATION.into(),
            copy_as.into(),
        )])),
        ..Default::default()
    }
}

pub fn token_secret(account: &str, name: &str, vars: &BTreeMap<String, String>) -> Secret {
    Secret {
        metadata: copy_meta(
            account,
            token_secret_name(account, name),
            &token_copy_name(name),
            "token",
        ),
        type_: Some("Opaque".into()),
        data: Some(
            vars.iter()
                .map(|(k, v)| (k.clone(), ByteString(v.as_bytes().to_vec())))
                .collect(),
        ),
        ..Default::default()
    }
}

pub fn env_profiles_secret_name(account: &str) -> String {
    format!("envp-{account}")
}

pub fn env_profiles_secret(account: &str, profiles: &BTreeMap<String, Value>) -> Secret {
    Secret {
        metadata: copy_meta(
            account,
            env_profiles_secret_name(account),
            ENV_PROFILES_SECRET,
            "env-profiles",
        ),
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

/// Profiles stored in the env profiles Secret.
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

/// Builds one profile; `mcp` is a JSON object of MCP servers (Claude `mcpServers` format) or empty.
pub fn profile_value(
    description: &str,
    vars: &BTreeMap<String, String>,
    mcp: &str,
) -> Result<Value, String> {
    let mcp: Value = if mcp.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(mcp).map_err(|e| format!("MCP servers: {e}"))?
    };
    if !mcp.is_object() {
        return Err("MCP servers: a JSON object {\"name\": {...}}.".into());
    }
    Ok(json!({"description": description.trim(), "vars": vars, "mcp": mcp}))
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

/// The account's token sets: (name, variable names).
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

#[derive(Template)]
#[template(path = "tokens.html")]
struct TokensPage {
    csrf: Option<String>,
    user: Session,
    sets: Vec<(String, Vec<String>)>,
    form_name: String,
    form_vars: String,
    error: Option<String>,
}

async fn tokens_view(
    st: &AppState,
    user: Session,
    a: &Account,
    form: (String, String),
    error: Option<String>,
) -> Result<Response, AppError> {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let sets = token_sets(st, &a.name_any()).await?;
    Ok((
        status,
        page(TokensPage {
            csrf: Some(user.csrf.clone()),
            user,
            sets,
            form_name: form.0,
            form_vars: form.1,
            error,
        })?,
    )
        .into_response())
}

async fn tokens_page(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    tokens_view(&st, user, &a, Default::default(), None).await
}

#[derive(Deserialize)]
struct TokenForm {
    csrf: String,
    name: String,
    vars: String,
}

async fn token_save(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<TokenForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let acc = a.name_any();
    let name = f.name.trim().to_string();
    if !valid_name(&name) {
        let e = "Name: lowercase letters, digits and -, at most 30.".to_string();
        return tokens_view(&st, user, &a, (f.name, f.vars), Some(e)).await;
    }
    let current = api_(&st)
        .get_opt(&token_secret_name(&acc, &name))
        .await
        .map_err(AppError::kube)?
        .map(|s| secret_strings(&s))
        .unwrap_or_default();
    let vars = match parse_vars(&f.vars, &current, true) {
        Ok(v) if v.is_empty() => Err("Add at least one KEY=value line.".to_string()),
        other => other,
    };
    let vars = match vars {
        Ok(v) => v,
        Err(e) => return tokens_view(&st, user, &a, (f.name, f.vars), Some(e)).await,
    };
    let secret = token_secret(&acc, &name, &vars);
    api_(&st)
        .patch(
            &token_secret_name(&acc, &name),
            &ssa(),
            &Patch::Apply(&secret),
        )
        .await
        .map_err(AppError::kube)?;
    let keys: Vec<_> = vars.keys().cloned().collect();
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "token.save",
            &format!("{acc}/{name}"),
            keys.join(","),
        ))
        .await;
    Ok(Redirect::to("/tokens").into_response())
}

#[derive(Deserialize)]
struct CsrfOnly {
    csrf: String,
}

async fn token_delete(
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
    if valid_name(&name) {
        match api_(&st)
            .delete(&token_secret_name(&acc, &name), &DeleteParams::default())
            .await
        {
            Ok(_) => {}
            Err(kube::Error::Api(e)) if e.code == 404 => {}
            Err(e) => return Err(AppError::kube(e)),
        }
        st.0.audit
            .record(crate::audit::Audit::event(
                &user,
                "token.delete",
                &format!("{acc}/{name}"),
                "",
            ))
            .await;
    }
    Ok(Redirect::to("/tokens").into_response())
}

// ---- env profiles

#[derive(Clone)]
pub struct ProfileView {
    pub name: String,
    pub description: String,
    pub vars: String,
    pub mcp: String,
}

#[derive(Template)]
#[template(path = "agent_envs.html")]
struct ProfilesPage {
    csrf: Option<String>,
    user: Session,
    profiles: Vec<ProfileView>,
    form: ProfileView,
    error: Option<String>,
}

fn view(name: &str, p: &Value) -> ProfileView {
    let vars = p["vars"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let mcp = match &p["mcp"] {
        Value::Object(m) if !m.is_empty() => {
            serde_json::to_string_pretty(&p["mcp"]).unwrap_or_default()
        }
        _ => String::new(),
    };
    ProfileView {
        name: name.into(),
        description: p["description"].as_str().unwrap_or_default().into(),
        vars,
        mcp,
    }
}

async fn load_profiles(st: &AppState, acc: &str) -> Result<BTreeMap<String, Value>, AppError> {
    let s = api_(st)
        .get_opt(&env_profiles_secret_name(acc))
        .await
        .map_err(AppError::kube)?;
    Ok(profiles_of(s.as_ref()))
}

async fn profiles_view(
    st: &AppState,
    user: Session,
    a: &Account,
    form: ProfileView,
    error: Option<String>,
) -> Result<Response, AppError> {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let profiles = load_profiles(st, &a.name_any())
        .await?
        .iter()
        .map(|(n, p)| view(n, p))
        .collect();
    Ok((
        status,
        page(ProfilesPage {
            csrf: Some(user.csrf.clone()),
            user,
            profiles,
            form,
            error,
        })?,
    )
        .into_response())
}

fn empty_form() -> ProfileView {
    ProfileView {
        name: String::new(),
        description: String::new(),
        vars: String::new(),
        mcp: String::new(),
    }
}

async fn profiles_page(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    profiles_view(&st, user, &a, empty_form(), None).await
}

#[derive(Deserialize)]
struct ProfileForm {
    csrf: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    vars: String,
    #[serde(default)]
    mcp: String,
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
    let form = ProfileView {
        name: f.name.clone(),
        description: f.description.clone(),
        vars: f.vars.clone(),
        mcp: f.mcp.clone(),
    };
    let name = f.name.trim().to_string();
    let mut profiles = load_profiles(&st, &acc).await?;
    let value = if !valid_name(&name) {
        Err("Name: lowercase letters, digits and -, at most 30.".to_string())
    } else {
        parse_vars(&f.vars, &BTreeMap::new(), false)
            .and_then(|vars| profile_value(&f.description, &vars, &f.mcp))
    };
    let value = match value {
        Ok(v) => v,
        Err(e) => return profiles_view(&st, user, &a, form, Some(e)).await,
    };
    profiles.insert(name.clone(), value);
    save_profiles(&st, &acc, &profiles).await?;
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "env-profile.save",
            &format!("{acc}/{name}"),
            "",
        ))
        .await;
    Ok(Redirect::to("/agent-envs").into_response())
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
                "env-profile.delete",
                &format!("{acc}/{name}"),
                "",
            ))
            .await;
    }
    Ok(Redirect::to("/agent-envs").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vars() {
        let cur = BTreeMap::from([("GH_TOKEN".to_string(), "old".to_string())]);
        let v = parse_vars("# c\nGH_TOKEN\nOPENAI_API_KEY = sk-1=2 \n\n", &cur, true).unwrap();
        assert_eq!(v["GH_TOKEN"], "old");
        assert_eq!(v["OPENAI_API_KEY"], " sk-1=2");
        assert!(
            parse_vars("NEW", &cur, true)
                .unwrap_err()
                .contains("no value")
        );
        assert!(parse_vars("1X=a", &cur, true).is_err());
        assert!(
            parse_vars("MULTICA_TOKEN=x", &cur, true)
                .unwrap_err()
                .contains("machine itself")
        );
        assert!(parse_vars("MULTICA_X=x", &cur, false).is_ok());
    }

    #[test]
    fn secrets() {
        let vars = BTreeMap::from([("GH_TOKEN".to_string(), "t".to_string())]);
        let s = token_secret("alice-1", "github", &vars);
        assert_eq!(s.metadata.name.as_deref(), Some("tok-alice-1-github"));
        assert_eq!(
            s.metadata.annotations.as_ref().unwrap()[COPY_AS_ANNOTATION],
            "token-github"
        );
        assert_eq!(s.metadata.labels.as_ref().unwrap()[COPY_LABEL], "true");
        assert_eq!(s.data.as_ref().unwrap()["GH_TOKEN"].0, b"t");

        let p = profile_value(" Gitea ", &vars, r#"{"gitea": {"command": "gitea-mcp"}}"#).unwrap();
        assert_eq!(p["description"], "Gitea");
        assert!(profile_value("", &vars, "[1]").is_err());
        assert!(profile_value("", &vars, "{oops").is_err());
        let all = BTreeMap::from([("gitea".to_string(), p)]);
        let s = env_profiles_secret("alice-1", &all);
        assert_eq!(
            s.metadata.annotations.as_ref().unwrap()[COPY_AS_ANNOTATION],
            "env-profiles"
        );
        let back = profiles_of(Some(&s));
        assert_eq!(back["gitea"]["vars"]["GH_TOKEN"], "t");
        let v = view("gitea", &back["gitea"]);
        assert_eq!(v.vars, "GH_TOKEN=t");
        assert!(v.mcp.contains("gitea-mcp"));
    }
}
