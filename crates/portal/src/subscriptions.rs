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
//! Getting a credential: the page opens a CLI's login command in a terminal on one of the user's
//! running machines (`claude setup-token` prints the token to paste here).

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

use crate::secrets::{
    SUBSCRIPTION_PREFIX, load_profiles, parse_vars, save_profiles, valid_name, vars_of, vars_text,
};
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/subscriptions", get(list).post(save))
        .route("/subscriptions/{name}/delete", post(delete))
        .route("/subscriptions/login", get(login))
}

/// An agent CLI a subscription can be for. `id` is the Multica runtime `provider`.
pub struct Harness {
    pub id: &'static str,
    pub label: &'static str,
    /// Variables a new subscription of this type starts with.
    pub vars: &'static [&'static str],
    /// What to put into them.
    pub hint: &'static str,
}

pub const HARNESSES: &[Harness] = &[
    Harness {
        id: "claude",
        label: "Claude Code",
        vars: &[CLAUDE_TOKEN_VAR],
        hint: "the token `claude setup-token` prints (Pro/Max plan); or ANTHROPIC_API_KEY for an API key",
    },
    Harness {
        id: "codex",
        label: "Codex",
        vars: &["OPENAI_API_KEY"],
        hint: "an OpenAI API key",
    },
    Harness {
        id: "opencode",
        label: "OpenCode",
        vars: &["OPENCODE_API_KEY"],
        hint: "an OpenCode Zen/Go key, or the API key variable of another provider",
    },
    Harness {
        id: "pi",
        label: "Pi",
        vars: &[],
        hint: "the API key variable of the provider, e.g. ANTHROPIC_API_KEY or OPENCODE_API_KEY",
    },
    Harness {
        id: "omp",
        label: "Oh My Pi",
        vars: &[],
        hint: "the API key variable of the provider, e.g. ANTHROPIC_API_KEY or OPENCODE_API_KEY",
    },
];

/// Variable Claude Code reads a `claude setup-token` token from.
pub const CLAUDE_TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";

impl Harness {
    /// `VAR=` lines a new subscription of this harness starts with (the form's `data-template`).
    pub fn template(&self) -> String {
        self.vars
            .iter()
            .map(|v| format!("{v}="))
            .collect::<Vec<_>>()
            .join("\n")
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
    pub fn vars_text(&self) -> String {
        vars_text(&self.vars)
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

/// Checks a submitted subscription. `exists`: a subscription of that name is stored already.
pub fn check(
    name: &str,
    harness_id: &str,
    description: &str,
    vars: &str,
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
    if harness(harness_id).is_none() {
        return Err("Pick the CLI this subscription is for.".into());
    }
    let mut vars = parse_vars(vars)?;
    if vars.is_empty() {
        return Err("A subscription needs at least one variable.".into());
    }
    if let Some(raw) = vars.get(CLAUDE_TOKEN_VAR).cloned() {
        if harness_id != "claude" {
            return Err(format!(
                "{CLAUDE_TOKEN_VAR} is for Claude Code subscriptions."
            ));
        }
        let Some(t) = clean_claude_token(&raw) else {
            return Err(format!(
                "{CLAUDE_TOKEN_VAR} is not a Claude token: paste the sk-ant-… value that `claude setup-token` printed."
            ));
        };
        vars.insert(CLAUDE_TOKEN_VAR.into(), t);
    }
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
    harnesses: &'static [Harness],
    machines: Vec<(String, String)>,
    logins: Vec<String>,
    /// The form to show again after an error (its dialog opens on load), with the variables as typed.
    form: Subscription,
    form_text: String,
    editing: bool,
    error: Option<String>,
}

impl SubscriptionsPage {
    /// Empty form for a new subscription (Claude Code first).
    fn new_form(&self) -> Subscription {
        Subscription {
            harness: HARNESSES[0].id.into(),
            ..Default::default()
        }
    }
    /// Text of the new-subscription form: what was typed after an error, else the first
    /// harness's variables.
    fn new_text(&self) -> String {
        if self.error.is_some() && !self.editing {
            self.form_text.clone()
        } else {
            HARNESSES[0].template()
        }
    }
}

async fn render(
    st: &AppState,
    user: Session,
    a: &Account,
    form: Subscription,
    form_text: String,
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
    Ok((
        status,
        page(SubscriptionsPage {
            csrf: Some(user.csrf.clone()),
            user,
            subscriptions: subscriptions_of(&stored?),
            harnesses: HARNESSES,
            machines: machines?,
            logins: crate::terminal::login_names(&st.0.config),
            form,
            form_text,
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
    render(
        &st,
        user,
        &a,
        Subscription::default(),
        String::new(),
        false,
        None,
    )
    .await
}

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
    #[serde(default)]
    vars: String,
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
    let checked = check(
        &f.name,
        &harness_id,
        &f.description,
        &f.vars,
        editing,
        stored.contains_key(&key),
    );
    let sub = match checked {
        Ok(s) => s,
        Err(e) => {
            let form = Subscription {
                name: f.name.trim().into(),
                harness: harness_id,
                description: f.description.clone(),
                vars: BTreeMap::new(),
            };
            return render(&st, user, &a, form, f.vars.clone(), editing, Some(e)).await;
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
            "CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-abcdef0123456789",
            false,
            false,
        )
        .unwrap();
        assert_eq!(ok.description, "Max plan");
        let v = ok.value();
        assert_eq!(v["harness"], "claude");
        assert_eq!(v["vars"][CLAUDE_TOKEN_VAR], "sk-ant-oat01-abcdef0123456789");
        let stored = BTreeMap::from([(entry_name("max"), v), ("gh".to_string(), json!({}))]);
        assert_eq!(subscriptions_of(&stored), [ok]);

        let err = |n: &str, h: &str, vars: &str, exists: bool| {
            check(n, h, "", vars, false, exists).unwrap_err()
        };
        assert!(err("Max", "claude", "A=1", false).contains("Name"));
        assert!(err("max", "claude", "A=1", true).contains("exists"));
        assert!(err("max", "vim", "A=1", false).contains("CLI"));
        assert!(err("max", "claude", "", false).contains("at least one"));
        assert!(err("max", "claude", "CLAUDE_CODE_OAUTH_TOKEN=x", false).contains("not a Claude"));
        assert!(
            err(
                "max",
                "codex",
                "CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-abcdef0123456789",
                false
            )
            .contains("Claude Code")
        );
        assert!(err("max", "codex", "MULTICA_TOKEN=x", false).contains("machine itself"));
    }
}
