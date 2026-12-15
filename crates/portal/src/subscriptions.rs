//! Subscriptions (`/subscriptions`): the credentials of one agent CLI ("harness"), e.g. a Claude
//! Code subscription token. A subscription has a type — the harness it is for — and environment
//! variables; an agent of that harness uses at most one subscription, picked on the Agents page.
//! Several subscriptions of one harness can be used on one machine at the same time: every agent
//! gets its own subscription's variables for its tasks only.
//!
//! Storage: the agent profiles Secret (`crate::secrets`), entry `sub_<name>.json` =
//! `{"description", "harness", "vars", "mcpServers": []}`. Machines read it like any agent profile,
//! so the agent selects it through `AGENT_ENV_PROFILE=sub_<name>,<profiles…>` — the machine image
//! needs nothing new. For Claude Code the subscription is simply `CLAUDE_CODE_OAUTH_TOKEN`.
//!
//! The form asks for exactly one credential, depending on the CLI (HOME-25): a token / API key
//! (`CLAUDE_CODE_OAUTH_TOKEN`, `OPENCODE_API_KEY`) or the CLI's login file (`auth.json` of Codex,
//! Pi, Oh My Pi, stored as `CODEX_AUTH_JSON` / `PI_AUTH_JSON` / `OMP_AUTH_JSON`; the machine's
//! `agent-env-profile` writes it into the agent's home). A login file is pasted or taken from a
//! running machine after a login terminal ran the CLI's login there (`GET /v1/login-file`).

use std::collections::BTreeMap;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use kube::api::ListParams;
use kube::{Api, ResourceExt};
use serde::Deserialize;
use serde_json::{Value, json};

use api::{Account, Machine};

use crate::secrets::{SUBSCRIPTION_PREFIX, load_profiles, save_profiles, valid_name, vars_of};
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/subscriptions", get(list).post(save))
        .route("/subscriptions/{name}/delete", post(delete))
        .route("/subscriptions/login", get(login))
}

/// How a CLI's subscription credential is entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredKind {
    /// A token or API key in one input field.
    Secret,
    /// The CLI's login file (JSON), pasted or taken from a machine; the path is in the home.
    LoginFile(&'static str),
}

/// An agent CLI a subscription can be for. `id` is the Multica runtime `provider`.
pub struct Harness {
    pub id: &'static str,
    pub label: &'static str,
    /// The one variable the subscription sets.
    pub var: &'static str,
    pub kind: CredKind,
    /// Label of the credential field.
    pub field: &'static str,
    /// How to get the credential.
    pub hint: &'static str,
    /// Login command (`FLEET_LOGIN_COMMANDS` name) that produces it, if any.
    pub login: Option<&'static str>,
}

pub const HARNESSES: &[Harness] = &[
    Harness {
        id: "claude",
        label: "Claude Code",
        var: CLAUDE_TOKEN_VAR,
        kind: CredKind::Secret,
        field: "OAuth token",
        hint: "Run `claude setup-token` in a login terminal (Pro/Max plan) and paste the sk-ant-… token it prints.",
        login: Some("claude"),
    },
    Harness {
        id: "codex",
        label: "Codex",
        var: "CODEX_AUTH_JSON",
        kind: CredKind::LoginFile(".codex/auth.json"),
        field: "Login file ~/.codex/auth.json",
        hint: "Log in with `codex login` in a login terminal, then take its login file from that machine (or paste it).",
        login: Some("codex"),
    },
    Harness {
        id: "opencode",
        label: "OpenCode",
        var: "OPENCODE_API_KEY",
        kind: CredKind::Secret,
        field: "OPENCODE_API_KEY",
        hint: "An OpenCode Zen / Go API key.",
        login: None,
    },
    Harness {
        id: "pi",
        label: "Pi",
        var: "PI_AUTH_JSON",
        kind: CredKind::LoginFile(".pi/agent/auth.json"),
        field: "Login file ~/.pi/agent/auth.json",
        hint: "Run pi in a login terminal and log in with /login, then take its login file from that machine (or paste it).",
        login: Some("pi"),
    },
    Harness {
        id: "omp",
        label: "Oh My Pi",
        var: "OMP_AUTH_JSON",
        kind: CredKind::LoginFile(".omp/agent/auth.json"),
        field: "Login file ~/.omp/agent/auth.json",
        hint: "Run omp in a login terminal and log in with /login, then take its login file from that machine (or paste it).",
        login: Some("omp"),
    },
];

/// Variable Claude Code reads a `claude setup-token` token from.
pub const CLAUDE_TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";

impl Harness {
    /// Checks and normalises a credential of this CLI.
    pub fn clean(&self, raw: &str) -> Result<String, String> {
        match self.kind {
            CredKind::Secret if self.var == CLAUDE_TOKEN_VAR => clean_claude_token(raw).ok_or_else(|| {
                "That is not a Claude token: paste the sk-ant-… value that `claude setup-token` printed.".into()
            }),
            CredKind::Secret => {
                let t = raw.trim();
                if (8..=1024).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_graphic()) {
                    Ok(t.to_string())
                } else {
                    Err(format!("{}: 8 to 1024 characters without spaces.", self.field))
                }
            }
            CredKind::LoginFile(path) => clean_login_file(raw)
                .map_err(|e| format!("~/{path} is not a valid login file: {e}.")),
        }
    }
}

/// A login file: a non-empty JSON object (≤ 64 KiB), stored compact.
pub fn clean_login_file(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.len() > 64 * 1024 {
        return Err("larger than 64 KiB".into());
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(m)) if !m.is_empty() => Ok(Value::Object(m).to_string()),
        Ok(Value::Object(_)) => Err("it is empty: log in first".into()),
        Ok(_) => Err("expected a JSON object".into()),
        Err(e) => Err(format!("not JSON ({e})")),
    }
}

pub fn harness(id: &str) -> Option<&'static Harness> {
    HARNESSES.iter().find(|h| h.id == id)
}

/// Display label of a harness id (the id itself when unknown).
pub fn harness_label(id: &str) -> String {
    harness(id)
        .map(|h| h.label.to_string())
        .unwrap_or_else(|| id.to_string())
}

/// Key of a subscription in the agent profiles Secret.
pub fn entry_name(name: &str) -> String {
    format!("{SUBSCRIPTION_PREFIX}{name}")
}

/// A `claude setup-token` token (`sk-ant-…`); whitespace from copying out of a terminal (line
/// wraps) is removed.
pub fn clean_claude_token(raw: &str) -> Option<String> {
    let t: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    (t.starts_with("sk-ant-")
        && (20..=512).contains(&t.len())
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then_some(t)
}

/// A stored subscription.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subscription {
    pub name: String,
    pub harness: String,
    pub description: String,
    pub vars: BTreeMap<String, String>,
}

impl Subscription {
    pub fn harness_label(&self) -> String {
        harness_label(&self.harness)
    }
    pub fn var_names(&self) -> Vec<String> {
        self.vars.keys().cloned().collect()
    }
    /// What the list shows about the stored credential (never its value).
    pub fn credential_summary(&self) -> String {
        let Some(h) = harness(&self.harness) else {
            return format!("{} variable(s)", self.vars.len());
        };
        match (self.vars.contains_key(h.var), h.kind) {
            (true, CredKind::LoginFile(p)) => format!("login file ~/{p}"),
            (true, CredKind::Secret) => h.var.to_string(),
            // older subscriptions: free variables
            (false, _) => self.var_names().join(", "),
        }
    }
    pub fn value(&self) -> Value {
        json!({
            "description": self.description.trim(),
            "harness": self.harness,
            "vars": self.vars,
            api::mcp::PROFILE_REFS: [],
        })
    }
}

/// The subscriptions among the stored entries (sorted by name).
pub fn subscriptions_of(stored: &BTreeMap<String, Value>) -> Vec<Subscription> {
    stored
        .iter()
        .filter_map(|(k, v)| {
            Some(Subscription {
                name: k.strip_prefix(SUBSCRIPTION_PREFIX)?.to_string(),
                harness: v["harness"].as_str().unwrap_or_default().to_string(),
                description: v["description"].as_str().unwrap_or_default().to_string(),
                vars: vars_of(v),
            })
        })
        .collect()
}

/// Checks a submitted subscription. `credential`: the value typed for the CLI (empty: keep
/// `current`, the stored variables, when editing). `exists`: a subscription of that name is stored.
pub fn check(
    name: &str,
    harness_id: &str,
    description: &str,
    credential: &str,
    current: Option<&BTreeMap<String, String>>,
    editing: bool,
    exists: bool,
) -> Result<Subscription, String> {
    let name = name.trim();
    if !valid_name(name) {
        return Err("Name: lowercase letters, digits and -, at most 30.".into());
    }
    if !editing && exists {
        return Err(format!(
            "A subscription named {name} exists already; edit it instead."
        ));
    }
    let Some(h) = harness(harness_id) else {
        return Err("Pick the CLI this subscription is for.".into());
    };
    let vars = if credential.trim().is_empty() {
        match current {
            Some(v) if editing && !v.is_empty() => v.clone(),
            _ => return Err(format!("{}: {}", h.field, h.hint)),
        }
    } else {
        BTreeMap::from([(h.var.to_string(), h.clean(credential)?)])
    };
    Ok(Subscription {
        name: name.to_string(),
        harness: harness_id.to_string(),
        description: description.trim().chars().take(200).collect(),
        vars,
    })
}

// ------------------------------------------------------------------ handlers

async fn account(st: &AppState, user: &Session) -> Result<Result<Account, Response>, AppError> {
    Ok(st
        .0
        .account_of(user)
        .await?
        .ok_or_else(|| Redirect::to("/account").into_response()))
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

/// Running machines of the account (name, display name), for the login terminals.
async fn running_machines(st: &AppState, a: &Account) -> Result<Vec<(String, String)>, AppError> {
    let ns = api::account_namespace(&a.name_any());
    let mut out: Vec<(String, String)> = Api::<Machine>::namespaced(st.0.kube.clone(), &ns)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items
        .iter()
        .filter(|m| !m.spec.paused && m.metadata.deletion_timestamp.is_none())
        .map(|m| (m.name_any(), m.spec.display_name.clone()))
        .collect();
    out.sort();
    Ok(out)
}

#[derive(Template)]
#[template(path = "subscriptions.html")]
struct SubscriptionsPage {
    csrf: Option<String>,
    user: Session,
    subscriptions: Vec<Subscription>,
    harnesses: Vec<HarnessView>,
    machines: Vec<(String, String)>,
    logins: Vec<String>,
    /// The form to show again after an error (its dialog opens on load); credentials are not
    /// echoed back.
    form: Subscription,
    editing: bool,
    error: Option<String>,
}

impl SubscriptionsPage {
    /// Empty form for a new subscription (Claude Code first), or the one that failed.
    fn new_form(&self) -> Subscription {
        if self.error.is_some() && !self.editing {
            return self.form.clone();
        }
        Subscription {
            harness: HARNESSES[0].id.into(),
            ..Default::default()
        }
    }
    /// The error inside the dialog that failed (also shown on the page).
    fn dialog_error(&self, editing: bool) -> String {
        match &self.error {
            Some(e) if self.editing == editing => e.clone(),
            _ => String::new(),
        }
    }
}

/// A harness as the form shows it.
pub struct HarnessView {
    pub id: &'static str,
    pub label: &'static str,
    pub field: &'static str,
    pub hint: &'static str,
    /// Login file path below the home (login-file CLIs).
    pub file: Option<&'static str>,
    /// Login command, if this installation allows it.
    pub login: Option<&'static str>,
}

fn harness_views(logins: &[String]) -> Vec<HarnessView> {
    HARNESSES
        .iter()
        .map(|h| HarnessView {
            id: h.id,
            label: h.label,
            field: h.field,
            hint: h.hint,
            file: match h.kind {
                CredKind::LoginFile(p) => Some(p),
                CredKind::Secret => None,
            },
            login: h.login.filter(|l| logins.iter().any(|n| n == l)),
        })
        .collect()
}

async fn render(
    st: &AppState,
    user: Session,
    a: &Account,
    form: Subscription,
    editing: bool,
    error: Option<String>,
) -> Result<Response, AppError> {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let acc = a.name_any();
    let (stored, machines) = tokio::join!(load_profiles(st, &acc), running_machines(st, a));
    let logins = crate::terminal::login_names(&st.0.config);
    Ok((
        status,
        page(SubscriptionsPage {
            csrf: Some(user.csrf.clone()),
            user,
            subscriptions: subscriptions_of(&stored?),
            harnesses: harness_views(&logins),
            machines: machines?,
            logins,
            form,
            editing,
            error,
        })?,
    )
        .into_response())
}

async fn list(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    render(&st, user, &a, Subscription::default(), false, None).await
}

/// The form: one credential field per CLI (`cred_<cli>`, only the picked CLI's is used) and, for
/// login files, the machine to take the file from (`from_<cli>`).
#[derive(Deserialize)]
struct SubscriptionForm {
    csrf: String,
    name: String,
    #[serde(default)]
    editing: String,
    #[serde(default)]
    harness: String,
    #[serde(default)]
    description: String,
    #[serde(flatten)]
    fields: BTreeMap<String, String>,
}

/// A login file from a running machine of the account (after a login terminal ran there).
async fn login_file_from(
    st: &AppState,
    a: &Account,
    machine: &str,
    cli: &str,
) -> Result<String, String> {
    let ns = api::account_namespace(&a.name_any());
    let running = running_machines(st, a)
        .await
        .map_err(|_| "The cluster API is not available right now; please try again.".to_string())?;
    if !running.iter().any(|(n, _)| n == machine) {
        return Err(format!("Machine {machine} is not running."));
    }
    st.0.agent_login_file(&ns, machine, cli)
        .await
        .map_err(|e| format!("Could not read the login file from {machine}: {e}"))
}

async fn save(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<SubscriptionForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let acc = a.name_any();
    let editing = !f.editing.is_empty();
    let mut stored = load_profiles(&st, &acc).await?;
    let key = entry_name(f.name.trim());
    // the type of a stored subscription never changes (agents of that CLI use it)
    let harness_id = if editing {
        stored
            .get(&key)
            .and_then(|v| v["harness"].as_str())
            .unwrap_or(&f.harness)
            .to_string()
    } else {
        f.harness.clone()
    };
    let field = |p: &str| {
        f.fields
            .get(&format!("{p}_{harness_id}"))
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    };
    let mut credential = field("cred");
    let from = field("from");
    let mut checked = Ok(());
    if credential.is_empty() && !from.is_empty() {
        match login_file_from(&st, &a, &from, &harness_id).await {
            Ok(c) => credential = c,
            Err(e) => checked = Err(e),
        }
    }
    let current = stored.get(&key).map(vars_of);
    let checked = checked.and_then(|()| {
        check(
            &f.name,
            &harness_id,
            &f.description,
            &credential,
            current.as_ref(),
            editing,
            stored.contains_key(&key),
        )
    });
    let sub = match checked {
        Ok(s) => s,
        Err(e) => {
            let form = Subscription {
                name: f.name.trim().into(),
                harness: harness_id,
                description: f.description.clone(),
                vars: BTreeMap::new(),
            };
            return render(&st, user, &a, form, editing, Some(e)).await;
        }
    };
    stored.insert(key, sub.value());
    save_profiles(&st, &acc, &stored).await?;
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "subscription.save",
            &format!("{acc}/{}", sub.name),
            format!("{} vars {}", sub.harness, sub.var_names().join(",")),
        ))
        .await;
    Ok(Redirect::to("/subscriptions").into_response())
}

#[derive(Deserialize)]
struct CsrfOnly {
    csrf: String,
}

async fn delete(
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
    let mut stored = load_profiles(&st, &acc).await?;
    if valid_name(&name) && stored.remove(&entry_name(&name)).is_some() {
        save_profiles(&st, &acc, &stored).await?;
        st.0.audit
            .record(crate::audit::Audit::event(
                &user,
                "subscription.delete",
                &format!("{acc}/{name}"),
                "",
            ))
            .await;
    }
    Ok(Redirect::to("/subscriptions").into_response())
}

#[derive(Deserialize)]
struct LoginQuery {
    machine: String,
    login: String,
}

/// Opens a CLI's login command in a terminal on one of the user's machines (the terminal page
/// checks the permission again).
async fn login(
    State(st): State<AppState>,
    User(user): User,
    Query(q): Query<LoginQuery>,
) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    if !crate::terminal::login_names(&st.0.config).contains(&q.login) {
        return Err(AppError(StatusCode::NOT_FOUND, "unknown login".into()));
    }
    if !running_machines(&st, &a)
        .await?
        .iter()
        .any(|(n, _)| *n == q.machine)
    {
        return Err(AppError(
            StatusCode::NOT_FOUND,
            "no such running machine".into(),
        ));
    }
    Ok(Redirect::to(&format!(
        "/machines/{}/terminal?mode=login&login={}",
        q.machine, q.login
    ))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_tokens() {
        let t = "sk-ant-oat01-AbC_d-0123456789xyz";
        assert_eq!(clean_claude_token(t).as_deref(), Some(t));
        assert_eq!(
            clean_claude_token("sk-ant-oat01-AbC_d-01234\n56789xyz  ").as_deref(),
            Some(t)
        );
        assert_eq!(clean_claude_token("ghp_123456789012345678901234"), None);
        assert_eq!(clean_claude_token("sk-ant-oat01-a;rm -rf"), None);
    }

    #[test]
    fn checks() {
        let ok = check(
            "max",
            "claude",
            " Max plan ",
            "sk-ant-oat01-abcdef0123456789",
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(ok.description, "Max plan");
        let v = ok.value();
        assert_eq!(v["harness"], "claude");
        assert_eq!(v["vars"][CLAUDE_TOKEN_VAR], "sk-ant-oat01-abcdef0123456789");
        assert_eq!(ok.credential_summary(), CLAUDE_TOKEN_VAR);
        let stored = BTreeMap::from([(entry_name("max"), v), ("gh".to_string(), json!({}))]);
        assert_eq!(subscriptions_of(&stored), std::slice::from_ref(&ok));

        let err = |n: &str, h: &str, cred: &str, exists: bool| {
            check(n, h, "", cred, None, false, exists).unwrap_err()
        };
        assert!(err("Max", "claude", "x", false).contains("Name"));
        assert!(err("max", "claude", "x", true).contains("exists"));
        assert!(err("max", "vim", "x", false).contains("CLI"));
        assert!(err("max", "claude", "", false).contains("setup-token"));
        assert!(err("max", "claude", "ghp_123456789", false).contains("not a Claude"));
        assert!(err("max", "opencode", "has space x", false).contains("without spaces"));
        assert!(err("max", "pi", "[1]", false).contains("JSON object"));
        assert!(err("max", "pi", "{}", false).contains("empty"));
        assert!(err("max", "codex", "nope", false).contains("not JSON"));

        // a login file is stored compact under the CLI's variable
        let pi = check(
            "p",
            "pi",
            "",
            " {\"anthropic\": {\"type\": \"oauth\"}}\n",
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(pi.vars["PI_AUTH_JSON"], r#"{"anthropic":{"type":"oauth"}}"#);
        assert_eq!(pi.credential_summary(), "login file ~/.pi/agent/auth.json");
        let oc = check("o", "opencode", "", " sk-abcdef12 ", None, false, false).unwrap();
        assert_eq!(oc.vars["OPENCODE_API_KEY"], "sk-abcdef12");

        // editing without a new credential keeps the stored one (also older free variables)
        let old = BTreeMap::from([("ANTHROPIC_API_KEY".to_string(), "k".to_string())]);
        let kept = check("max", "claude", "new", "", Some(&old), true, true).unwrap();
        assert_eq!(kept.vars, old);
        assert_eq!(kept.credential_summary(), "ANTHROPIC_API_KEY");
        let replaced = check(
            "max",
            "claude",
            "",
            "sk-ant-oat01-abcdef0123456789",
            Some(&old),
            true,
            true,
        )
        .unwrap();
        assert_eq!(replaced.var_names(), [CLAUDE_TOKEN_VAR]);
    }
}
