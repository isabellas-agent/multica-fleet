//! Machines page (plan main.typ L376–383, L423–426): list with live phase (SSE), create, edit,
//! pause, resume, apply now, delete. Writes `Machine` objects only; the controller does the rest.

use std::convert::Infallible;
use std::time::Duration;

use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use futures_util::Stream;
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, ResourceExt};
use serde::Deserialize;
use serde_json::json;

use api::machine::{
    APPLY_NOW_ANNOTATION, MachineResources, MachineStorage, RELEASED_ANNOTATION, RELEASED_LABEL,
    UpdateSettings, machine_of_pvc,
};
use api::{Account, Machine, MachineSpec, UpdatePolicy};

use crate::account::MANAGER;
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(list))
        .route("/machines/rows", get(rows))
        .route("/machines/stream", get(stream))
        .route("/machines/new", get(new_form).post(create))
        .route("/machines/{name}/edit", get(edit_form).post(update))
        .route("/machines/{name}", get(detail))
        .route(
            "/machines/{name}/files",
            post(upload).layer(axum::extract::DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/machines/{name}/claude-token", post(claude_token))
        .route("/machines/{name}/pause", post(pause))
        .route("/machines/{name}/resume", post(resume))
        .route("/machines/{name}/apply-now", post(apply_now))
        .route("/machines/{name}/delete", get(delete_confirm).post(delete))
        .route("/volumes/{claim}/delete", post(volume_delete))
}

// ------------------------------------------------------------------ view

/// One table row.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    pub display_name: String,
    pub phase: String,
    pub node: String,
    pub tasks: String,
    pub resources: String,
    pub pending: Vec<String>,
    pub paused: bool,
    pub problem: Option<String>,
}

pub fn row(m: &Machine, cfg: &api::Config) -> Row {
    let st = m.status.clone().unwrap_or_default();
    let r = m.spec.resources.clone().unwrap_or_default();
    let phase = if m.metadata.deletion_timestamp.is_some() {
        "Deleting".to_string()
    } else {
        format!("{:?}", st.phase)
    };
    Row {
        name: m.name_any(),
        display_name: m.spec.display_name.clone(),
        phase,
        node: st.node.unwrap_or_default(),
        tasks: st.active_tasks.map(|n| n.to_string()).unwrap_or_default(),
        resources: format!(
            "{} CPU · {}",
            r.cpu_limit
                .as_deref()
                .unwrap_or(&cfg.default_machine_cpu_limit),
            r.memory_limit
                .as_deref()
                .unwrap_or(&cfg.default_machine_memory_limit)
        ),
        pending: st.pending_changes,
        paused: m.spec.paused,
        problem: st
            .conditions
            .iter()
            .find(|c| {
                c.status == "False"
                    && matches!(
                        c.reason.as_deref(),
                        Some("DrainFailed" | "ApplyFailed" | "StartTimeout" | "AgentsBound")
                    )
            })
            .and_then(|c| c.message.clone()),
    }
}

#[derive(Template)]
#[template(path = "_machines_rows.html")]
struct RowsPartial {
    rows: Vec<Row>,
    token: String,
}

#[derive(Template)]
#[template(path = "machines.html")]
struct ListPage {
    csrf: Option<String>,
    user: Session,
    rows: Vec<Row>,
    token: String,
    can_create: bool,
    max_machines: u32,
    /// Volumes of deleted machines that are kept for a while (R4).
    kept: Vec<Kept>,
}

/// The session's account, or a redirect to onboarding.
async fn account(st: &AppState, user: &Session) -> Result<Result<Account, Response>, AppError> {
    Ok(st
        .0
        .account_of(user)
        .await?
        .ok_or_else(|| Redirect::to("/account").into_response()))
}

fn ns(a: &Account) -> String {
    api::account_namespace(&a.name_any())
}

fn max_machines(a: &Account, cfg: &api::Config) -> u32 {
    a.spec
        .limits
        .as_ref()
        .and_then(|l| l.max_machines)
        .unwrap_or(cfg.default_max_machines_per_user)
}

async fn machines(st: &AppState, a: &Account) -> Result<Vec<Machine>, AppError> {
    let api: Api<Machine> = Api::namespaced(st.0.kube.clone(), &ns(a));
    let mut items = api
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    items.sort_by_key(|m| m.name_any());
    Ok(items)
}

/// A kept volume of a deleted machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub claim: String,
    pub machine: String,
    pub size: String,
    /// RFC 3339, as recorded by the controller.
    pub released: String,
    /// Empty when the volumes are kept forever.
    pub expires: String,
    pub expired: bool,
}

/// How long volumes of deleted machines are kept (account override, else installation default);
/// `None` = forever.
fn volume_retention(a: &Account, cfg: &api::Config) -> Option<std::time::Duration> {
    let d = a
        .spec
        .retention
        .as_ref()
        .and_then(|r| r.volumes.as_deref())
        .and_then(api::config::parse_duration)
        .unwrap_or(cfg.retention_volumes);
    (!d.is_zero()).then_some(d)
}

fn rfc3339(d: time::OffsetDateTime) -> String {
    d.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Kept volumes: PVCs the controller released on machine deletion.
async fn kept_volumes(st: &AppState, a: &Account) -> Result<Vec<Kept>, AppError> {
    let items = match Api::<PersistentVolumeClaim>::namespaced(st.0.kube.clone(), &ns(a))
        .list(&ListParams::default().labels(&format!("{RELEASED_LABEL}=true")))
        .await
    {
        Ok(l) => l.items,
        Err(kube::Error::Api(e)) if e.code == 404 => vec![],
        Err(e) => return Err(AppError::kube(e)),
    };
    let retention = volume_retention(a, &st.0.config);
    let mut out: Vec<Kept> = items
        .iter()
        .map(|pvc| {
            let claim = pvc.name_any();
            let released = pvc
                .annotations()
                .get(RELEASED_ANNOTATION)
                .cloned()
                .unwrap_or_default();
            let t = time::OffsetDateTime::parse(
                &released,
                &time::format_description::well_known::Rfc3339,
            )
            .ok();
            let expires = match (t, retention) {
                (Some(t), Some(d)) => {
                    let e = t + time::Duration::seconds(d.as_secs() as i64);
                    rfc3339(e)
                }
                _ => String::new(),
            };
            let expired = match (t, retention) {
                (Some(t), Some(d)) => {
                    t + time::Duration::seconds(d.as_secs() as i64)
                        <= time::OffsetDateTime::now_utc()
                }
                _ => false,
            };
            Kept {
                machine: machine_of_pvc(&claim).unwrap_or_default().to_string(),
                claim,
                size: pvc
                    .spec
                    .as_ref()
                    .and_then(|s| s.resources.as_ref())
                    .and_then(|r| r.requests.as_ref())
                    .and_then(|r| r.get("storage"))
                    .map(|q| q.0.clone())
                    .unwrap_or_default(),
                released,
                expires,
                expired,
            }
        })
        .collect();
    out.sort_by(|a, b| a.claim.cmp(&b.claim));
    Ok(out)
}

async fn list(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let ms = machines(&st, &a).await?;
    let max = max_machines(&a, &st.0.config);
    Ok(page(ListPage {
        csrf: Some(user.csrf.clone()),
        rows: ms.iter().map(|m| row(m, &st.0.config)).collect(),
        token: user.csrf.clone(),
        can_create: (ms.len() as u32) < max,
        max_machines: max,
        kept: kept_volumes(&st, &a).await?,
        user,
    })?
    .into_response())
}

async fn render_rows(st: &AppState, user: &Session, a: &Account) -> Result<String, AppError> {
    let ms = machines(st, a).await?;
    Ok(RowsPartial {
        rows: ms.iter().map(|m| row(m, &st.0.config)).collect(),
        token: user.csrf.clone(),
    }
    .render()?)
}

/// Table body only (fallback for clients without SSE, and tests).
async fn rows(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    Ok(Html(render_rows(&st, &user, &a).await?).into_response())
}

/// Live table: sends the rows whenever they change (polls the API every 3 s).
async fn stream(
    State(st): State<AppState>,
    User(user): User,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, Response> {
    let a = match account(&st, &user).await {
        Ok(Ok(a)) => a,
        Ok(Err(r)) => return Err(r),
        Err(e) => return Err(e.into_response()),
    };
    let s = futures_util::stream::unfold(
        (st, user, a, String::new()),
        |(st, user, a, last)| async move {
            loop {
                if let Ok(html) = render_rows(&st, &user, &a).await
                    && html != last
                {
                    let ev = Event::default().event("machines").data(html.clone());
                    return Some((Ok(ev), (st, user, a, html)));
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        },
    );
    Ok(Sse::new(s).keep_alive(KeepAlive::default()))
}

// ------------------------------------------------------------------ form

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MachineForm {
    pub csrf: String,
    #[serde(default)]
    pub name: String,
    pub display_name: String,
    pub profile: String,
    #[serde(default)]
    pub clis: String,
    #[serde(default)]
    pub max_concurrent_tasks: String,
    #[serde(default)]
    pub cpu_limit: String,
    #[serde(default)]
    pub memory_limit: String,
    #[serde(default)]
    pub data_size: String,
    #[serde(default)]
    pub policy: String,
    /// Checkboxes `token:<set>` (token sets passed as env).
    #[serde(flatten)]
    pub extra: std::collections::HashMap<String, String>,
}

impl MachineForm {
    fn from_machine(m: &Machine) -> Self {
        let s = &m.spec;
        let r = s.resources.clone().unwrap_or_default();
        Self {
            csrf: String::new(),
            name: m.name_any(),
            display_name: s.display_name.clone(),
            profile: s.profile.clone(),
            clis: s.clis.join(", "),
            max_concurrent_tasks: s
                .max_concurrent_tasks
                .map(|n| n.to_string())
                .unwrap_or_default(),
            cpu_limit: r.cpu_limit.unwrap_or_default(),
            memory_limit: r.memory_limit.unwrap_or_default(),
            data_size: s
                .storage
                .as_ref()
                .and_then(|x| x.data.clone())
                .unwrap_or_default(),
            policy: match s.update.as_ref().map(|u| &u.policy) {
                Some(UpdatePolicy::Now) => "now".into(),
                _ => "whenIdle".into(),
            },
            extra: s
                .env_from
                .iter()
                .filter_map(|e| e.secret_ref.name.strip_prefix("token-"))
                .map(|n| (format!("token:{n}"), "on".to_string()))
                .collect(),
        }
    }
}

/// Machine name: DNS label, short enough for `<name>-docker` PVCs and `<name>-0` pods.
pub fn valid_name(n: &str) -> bool {
    (1..=30).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && !n.ends_with('-')
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Kubernetes quantity like `2`, `500m`, `16Gi`.
pub fn valid_quantity(q: &str) -> bool {
    api::config::parse_quantity(q).is_some()
}

fn opt(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Checks the form and builds the spec. `current` keeps fields this form does not edit
/// (paused, env, other resources/storage). `profiles` = names the user may pick.
pub fn spec_from_form(
    f: &MachineForm,
    current: Option<&MachineSpec>,
    profiles: &[String],
    token_sets: &[String],
    cfg: &api::Config,
) -> Result<MachineSpec, String> {
    let display_name = f.display_name.trim();
    if display_name.is_empty() || display_name.len() > 64 {
        return Err("Display name: 1–64 characters.".into());
    }
    if !profiles.iter().any(|p| p == f.profile.trim()) {
        return Err("Pick one of the listed machine profiles.".into());
    }
    let clis: Vec<String> = f
        .clis
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if clis.iter().any(|c| {
        c.len() > 32
            || !c
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }) {
        return Err("CLIs: names like claude, codex, pi, separated by commas.".into());
    }
    let max_tasks = match opt(&f.max_concurrent_tasks) {
        None => None,
        Some(v) => match v.parse::<u32>() {
            Ok(n) if (1..=64).contains(&n) => Some(n),
            _ => return Err("Parallel tasks: a number from 1 to 64.".into()),
        },
    };
    for (label, v, max) in [
        ("CPU limit", &f.cpu_limit, &cfg.max_machine_cpu_limit),
        (
            "Memory limit",
            &f.memory_limit,
            &cfg.max_machine_memory_limit,
        ),
        ("Data volume", &f.data_size, &cfg.max_storage_data_size),
    ] {
        let Some(q) = opt(v) else { continue };
        let Some(value) = api::config::parse_quantity(&q) else {
            return Err(format!("{label}: a size like 4, 500m, 16Gi."));
        };
        if api::config::parse_quantity(max).is_some_and(|m| value > m) {
            return Err(format!("{label}: at most {max}."));
        }
    }
    let policy = match f.policy.as_str() {
        "now" => UpdatePolicy::Now,
        "" | "whenIdle" => UpdatePolicy::WhenIdle,
        _ => return Err("Unknown update policy.".into()),
    };

    let mut spec = current.cloned().unwrap_or_default();
    spec.display_name = display_name.to_string();
    spec.profile = f.profile.trim().to_string();
    spec.clis = clis;
    spec.max_concurrent_tasks = max_tasks;
    let mut r = spec.resources.clone().unwrap_or_default();
    r.cpu_limit = opt(&f.cpu_limit);
    r.memory_limit = opt(&f.memory_limit);
    spec.resources = (r != MachineResources::default()).then_some(r);
    let mut s = spec.storage.clone().unwrap_or_default();
    s.data = opt(&f.data_size);
    spec.storage = (s != MachineStorage::default()).then_some(s);
    spec.update = (policy != UpdatePolicy::WhenIdle).then_some(UpdateSettings { policy });
    let mut chosen: Vec<&String> = token_sets
        .iter()
        .filter(|t| f.extra.contains_key(&format!("token:{t}")))
        .collect();
    chosen.sort();
    spec.env_from = chosen
        .into_iter()
        .map(|t| api::machine::EnvFromSecret {
            secret_ref: api::LocalRef {
                name: crate::secrets::token_copy_name(t),
            },
        })
        .collect();
    Ok(spec)
}

#[derive(Template)]
#[template(path = "machine_form.html")]
struct FormPage {
    csrf: Option<String>,
    user: Session,
    form: MachineForm,
    profiles: Vec<String>,
    editing: bool,
    error: Option<String>,
    default_cpu: String,
    default_memory: String,
    default_data: String,
    max_cpu: String,
    max_memory: String,
    max_data: String,
    tokens: Vec<(String, bool)>,
}

/// Profiles a machine may use: the declarative ones in `fleet-system`.
async fn profiles(st: &AppState, _a: &Account) -> Result<Vec<String>, AppError> {
    Ok(crate::profiles::shared(st)
        .await?
        .iter()
        .map(|p| p.name_any())
        .collect())
}

fn form_page(
    st: &AppState,
    user: Session,
    form: MachineForm,
    (profiles, tokens): (Vec<String>, Vec<String>),
    editing: bool,
    error: Option<String>,
) -> Result<Html<String>, AppError> {
    let c = &st.0.config;
    page(FormPage {
        csrf: Some(user.csrf.clone()),
        user,
        profiles,
        editing,
        error,
        default_cpu: c.default_machine_cpu_limit.clone(),
        default_memory: c.default_machine_memory_limit.clone(),
        default_data: c.storage_data_size.clone(),
        max_cpu: c.max_machine_cpu_limit.clone(),
        max_memory: c.max_machine_memory_limit.clone(),
        max_data: c.max_storage_data_size.clone(),
        tokens: tokens
            .into_iter()
            .map(|t| {
                let on = form.extra.contains_key(&format!("token:{t}"));
                (t, on)
            })
            .collect(),
        form,
    })
}

async fn new_form(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let profiles = profiles(&st, &a).await?;
    let tokens: Vec<String> = crate::secrets::token_sets(&st, &a.name_any())
        .await?
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let form = MachineForm {
        profile: profiles
            .first()
            .cloned()
            .unwrap_or_else(|| "default".into()),
        policy: "whenIdle".into(),
        ..Default::default()
    };
    Ok(form_page(&st, user, form, (profiles, tokens), false, None)?.into_response())
}

fn csrf_check(user: &Session, token: &str) -> Result<(), AppError> {
    if user.csrf_ok(token) {
        Ok(())
    } else {
        Err(AppError(StatusCode::FORBIDDEN, "invalid CSRF token".into()))
    }
}

fn ssa() -> PatchParams {
    PatchParams::apply(MANAGER).force()
}

async fn create(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<MachineForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let profiles = profiles(&st, &a).await?;
    let tokens: Vec<String> = crate::secrets::token_sets(&st, &a.name_any())
        .await?
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let existing = machines(&st, &a).await?;
    let name = f.name.trim().to_string();
    let error = if !valid_name(&name) {
        Some(
            "Name: lowercase letters, digits and -, starting with a letter, at most 30."
                .to_string(),
        )
    } else if existing.iter().any(|m| m.name_any() == name) {
        Some(format!("A machine named {name} exists already."))
    } else if existing.len() as u32 >= max_machines(&a, &st.0.config) {
        Some("You have reached your machine limit.".to_string())
    } else {
        None
    };
    let spec = match error
        .map(Err)
        .unwrap_or_else(|| spec_from_form(&f, None, &profiles, &tokens, &st.0.config))
    {
        Ok(s) => s,
        Err(e) => {
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                form_page(&st, user, f, (profiles, tokens), false, Some(e))?,
            )
                .into_response());
        }
    };
    let m = Machine::new(&name, spec);
    Api::<Machine>::namespaced(st.0.kube.clone(), &ns(&a))
        .patch(&name, &ssa(), &Patch::Apply(&m))
        .await
        .map_err(AppError::kube)?;
    audit(&st, &user, "machine.create", &a, &name, "").await;
    Ok(Redirect::to("/").into_response())
}

async fn get_machine(st: &AppState, a: &Account, name: &str) -> Result<Option<Machine>, AppError> {
    Api::<Machine>::namespaced(st.0.kube.clone(), &ns(a))
        .get_opt(name)
        .await
        .map_err(AppError::kube)
}

fn not_found() -> AppError {
    AppError(StatusCode::NOT_FOUND, "no such machine".into())
}

async fn edit_form(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let m = get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    let profiles = profiles(&st, &a).await?;
    let tokens: Vec<String> = crate::secrets::token_sets(&st, &a.name_any())
        .await?
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    Ok(form_page(
        &st,
        user,
        MachineForm::from_machine(&m),
        (profiles, tokens),
        true,
        None,
    )?
    .into_response())
}

async fn update(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(mut f): Form<MachineForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let m = get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    let profiles = profiles(&st, &a).await?;
    let tokens: Vec<String> = crate::secrets::token_sets(&st, &a.name_any())
        .await?
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    f.name = name.clone();
    let spec = match spec_from_form(&f, Some(&m.spec), &profiles, &tokens, &st.0.config) {
        Ok(s) => s,
        Err(e) => {
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                form_page(&st, user, f, (profiles, tokens), true, Some(e))?,
            )
                .into_response());
        }
    };
    let new = Machine::new(&name, spec);
    Api::<Machine>::namespaced(st.0.kube.clone(), &ns(&a))
        .patch(&name, &ssa(), &Patch::Apply(&new))
        .await
        .map_err(AppError::kube)?;
    audit(&st, &user, "machine.update", &a, &name, "").await;
    Ok(Redirect::to("/").into_response())
}

#[derive(Deserialize)]
struct CsrfOnly {
    csrf: String,
}

/// Small actions are merge patches: they must not take over the form's fields.
async fn audit(
    st: &AppState,
    user: &Session,
    action: &str,
    a: &Account,
    machine: &str,
    detail: &str,
) {
    st.0.audit
        .record(crate::audit::Audit::event(
            user,
            action,
            &format!("{}/{machine}", ns(a)),
            detail,
        ))
        .await;
}

async fn action(
    st: &AppState,
    user: &Session,
    name: &str,
    csrf: &str,
    what: &str,
    body: serde_json::Value,
) -> Result<Response, AppError> {
    csrf_check(user, csrf)?;
    let a = match account(st, user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    get_machine(st, &a, name).await?.ok_or_else(not_found)?;
    Api::<Machine>::namespaced(st.0.kube.clone(), &ns(&a))
        .patch(name, &PatchParams::default(), &Patch::Merge(&body))
        .await
        .map_err(AppError::kube)?;
    audit(st, user, what, &a, name, "").await;
    Ok(Redirect::to("/").into_response())
}

async fn pause(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    action(
        &st,
        &user,
        &name,
        &f.csrf,
        "machine.pause",
        json!({"spec": {"paused": true}}),
    )
    .await
}

async fn resume(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    action(
        &st,
        &user,
        &name,
        &f.csrf,
        "machine.resume",
        json!({"spec": {"paused": false}}),
    )
    .await
}

async fn apply_now(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    action(
        &st,
        &user,
        &name,
        &f.csrf,
        "machine.apply-now",
        json!({"metadata": {"annotations": {APPLY_NOW_ANNOTATION: "true"}}}),
    )
    .await
}

#[derive(Template)]
#[template(path = "machine_delete.html")]
struct DeletePage {
    csrf: Option<String>,
    user: Session,
    name: String,
    keep_volumes: bool,
}

async fn delete_confirm(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    Ok(page(DeletePage {
        csrf: Some(user.csrf.clone()),
        user,
        name,
        keep_volumes: st.0.config.storage_reclaim_policy == api::config::ReclaimPolicy::Retain,
    })?
    .into_response())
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
    get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    Api::<Machine>::namespaced(st.0.kube.clone(), &ns(&a))
        .delete(&name, &DeleteParams::default())
        .await
        .map_err(AppError::kube)?;
    audit(&st, &user, "machine.delete", &a, &name, "").await;
    Ok(Redirect::to("/").into_response())
}

/// Deletes one kept volume of a deleted machine ("delete now"); the retention sweep would do it
/// later anyway.
async fn volume_delete(
    State(st): State<AppState>,
    User(user): User,
    Path(claim): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    if api::machine::machine_of_pvc(&claim).is_none() {
        return Err(not_found());
    }
    let api = Api::<PersistentVolumeClaim>::namespaced(st.0.kube.clone(), &ns(&a));
    let pvc = api.get_opt(&claim).await.map_err(AppError::kube)?;
    let Some(_pvc) = pvc.filter(|p| {
        p.annotations().contains_key(RELEASED_ANNOTATION)
            && p.labels().get(RELEASED_LABEL).map(String::as_str) == Some("true")
    }) else {
        return Err(not_found());
    };
    api.delete(&claim, &DeleteParams::default())
        .await
        .map_err(AppError::kube)?;
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "volume.delete",
            &format!("{}/{claim}", ns(&a)),
            "",
        ))
        .await;
    Ok(Redirect::to("/").into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_tokens() {
        let t = "sk-ant-oat01-AbC_d-0123456789xyz";
        assert_eq!(clean_claude_token(t).as_deref(), Some(t));
        // copied out of a terminal: wrapped, with the export prefix
        let wrapped = "CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-AbC_d-01234\n56789xyz  ";
        assert_eq!(clean_claude_token(wrapped).as_deref(), Some(t));
        assert_eq!(clean_claude_token("ghp_123456789012345678901234"), None);
        assert_eq!(clean_claude_token("sk-ant-oat01-a;rm -rf"), None);
        assert_eq!(clean_claude_token(""), None);
    }

    #[test]
    fn token_set_attached_once() {
        let spec = MachineSpec::default();
        let once = with_token_set(&spec, "claude");
        assert_eq!(once.env_from.len(), 1);
        assert_eq!(once.env_from[0].secret_ref.name, "token-claude");
        assert_eq!(with_token_set(&once, "claude"), once);
        let two = with_token_set(&once, "a-first");
        assert_eq!(two.env_from[0].secret_ref.name, "token-a-first");
    }

    fn cfg() -> api::Config {
        api::Config::from_vars([("FLEET_MULTICA_SERVER_URL", "http://m")]).unwrap()
    }

    fn form() -> MachineForm {
        MachineForm {
            csrf: "x".into(),
            name: "web".into(),
            display_name: " Web box ".into(),
            profile: "default".into(),
            clis: "claude, codex pi".into(),
            max_concurrent_tasks: "2".into(),
            cpu_limit: "4".into(),
            memory_limit: "".into(),
            data_size: "200Gi".into(),
            policy: "now".into(),
            extra: [("token:github".to_string(), "on".to_string())].into(),
        }
    }

    #[test]
    fn names_and_quantities() {
        assert!(valid_name("web-1"));
        for bad in ["", "1web", "web-", "Web", "a_b", &"a".repeat(31)] {
            assert!(!valid_name(bad), "{bad}");
        }
        for ok in ["2", "500m", "16Gi", "1.5", "100G"] {
            assert!(valid_quantity(ok), "{ok}");
        }
        for bad in ["", "Gi", "0", "-1", "16gb", "1e3", "x"] {
            assert!(!valid_quantity(bad), "{bad}");
        }
    }

    #[test]
    fn spec_from_valid_form() {
        let s = spec_from_form(
            &form(),
            None,
            &["default".into()],
            &["github".into()],
            &cfg(),
        )
        .unwrap();
        assert_eq!(s.display_name, "Web box");
        assert_eq!(s.clis, ["claude", "codex", "pi"]);
        assert_eq!(s.max_concurrent_tasks, Some(2));
        let r = s.resources.unwrap();
        assert_eq!((r.cpu_limit.as_deref(), r.memory_limit), (Some("4"), None));
        assert_eq!(s.storage.unwrap().data.as_deref(), Some("200Gi"));
        assert_eq!(s.update.unwrap().policy, UpdatePolicy::Now);
        assert_eq!(s.env_from[0].secret_ref.name, "token-github");
    }

    #[test]
    fn edit_keeps_other_fields() {
        let mut cur = MachineSpec {
            paused: true,
            ..Default::default()
        };
        cur.resources = Some(MachineResources {
            cpu_request: Some("2".into()),
            ..Default::default()
        });
        let mut f = form();
        f.cpu_limit = String::new();
        f.data_size = String::new();
        f.policy = "whenIdle".into();
        let s = spec_from_form(&f, Some(&cur), &["default".into()], &[], &cfg()).unwrap();
        assert!(s.paused);
        assert_eq!(s.resources.unwrap().cpu_request.as_deref(), Some("2"));
        assert!(s.storage.is_none() && s.update.is_none());
    }

    #[test]
    fn form_errors() {
        let p = ["default".to_string()];
        let c = cfg();
        let err = |f: MachineForm| spec_from_form(&f, None, &p, &[], &c).unwrap_err();
        // server-side maximums (FLEET_MAX_*): defaults 16 CPU, 64Gi, 1Ti
        for (f, msg) in [
            (
                MachineForm {
                    cpu_limit: "64".into(),
                    ..form()
                },
                "CPU limit: at most 16.",
            ),
            (
                MachineForm {
                    memory_limit: "65Gi".into(),
                    ..form()
                },
                "Memory limit: at most 64Gi.",
            ),
            (
                MachineForm {
                    data_size: "2Ti".into(),
                    ..form()
                },
                "Data volume: at most 1Ti.",
            ),
        ] {
            assert_eq!(err(f), msg);
        }
        assert!(
            spec_from_form(
                &MachineForm {
                    cpu_limit: "16".into(),
                    ..form()
                },
                None,
                &p,
                &[],
                &c
            )
            .is_ok()
        );
        assert!(
            err(MachineForm {
                profile: "other".into(),
                ..form()
            })
            .contains("profile")
        );
        assert!(
            err(MachineForm {
                display_name: " ".into(),
                ..form()
            })
            .contains("Display")
        );
        assert!(
            err(MachineForm {
                clis: "Claude".into(),
                ..form()
            })
            .contains("CLIs")
        );
        assert!(
            err(MachineForm {
                max_concurrent_tasks: "0".into(),
                ..form()
            })
            .contains("Parallel")
        );
        assert!(
            err(MachineForm {
                memory_limit: "lots".into(),
                ..form()
            })
            .contains("Memory")
        );
        assert!(
            err(MachineForm {
                policy: "never".into(),
                ..form()
            })
            .contains("policy")
        );
    }

    #[test]
    fn rows() {
        let mut m = Machine::new(
            "web",
            MachineSpec {
                display_name: "Web".into(),
                ..Default::default()
            },
        );
        m.status = Some(api::MachineStatus {
            phase: api::MachinePhase::UpdatePending,
            active_tasks: Some(2),
            pending_changes: vec!["image".into()],
            ..Default::default()
        });
        let r = row(&m, &cfg());
        assert_eq!(r.phase, "UpdatePending");
        assert_eq!(r.tasks, "2");
        assert_eq!(r.resources, "8 CPU · 16Gi");
        assert_eq!(r.pending, ["image"]);
    }
}

// ------------------------------------------------------------------ machine page

#[derive(Template)]
#[template(path = "machine.html")]
struct DetailPage {
    csrf: Option<String>,
    user: Session,
    row: Row,
    image: String,
    runtimes: Vec<String>,
    status: Result<crate::agent::AgentStatus, String>,
    daemon_json: String,
    disk: Result<Vec<crate::agent::DiskUsage>, String>,
    notice: Option<String>,
    error: Option<String>,
    shell: bool,
    logins: Vec<String>,
    claude_login: bool,
}

async fn detail_page(
    st: &AppState,
    user: Session,
    a: &Account,
    m: &Machine,
    notice: Option<String>,
    error: Option<String>,
) -> Result<Html<String>, AppError> {
    let namespace = ns(a);
    let name = m.name_any();
    let online = m
        .status
        .as_ref()
        .is_some_and(|s| s.phase != api::MachinePhase::Paused)
        && m.metadata.deletion_timestamp.is_none();
    let (status, disk) = if online {
        tokio::join!(
            st.0.agent_status(&namespace, &name),
            st.0.agent_disk(&namespace, &name)
        )
    } else {
        (
            Err("machine is not running".into()),
            Err("machine is not running".into()),
        )
    };
    let daemon_json = status
        .as_ref()
        .ok()
        .and_then(|s| s.daemon.as_ref())
        .and_then(|d| serde_json::to_string_pretty(d).ok())
        .unwrap_or_default();
    let ms = m.status.clone().unwrap_or_default();
    page(DetailPage {
        csrf: Some(user.csrf.clone()),
        shell: crate::terminal::shell_allowed(a, &user, &st.0.config),
        claude_login: crate::terminal::login_names(&st.0.config)
            .iter()
            .any(|l| l == "claude"),
        logins: crate::terminal::login_names(&st.0.config),
        user,
        row: row(m, &st.0.config),
        image: ms.image.unwrap_or_default(),
        runtimes: ms
            .runtimes
            .iter()
            .map(|r| format!("{} (workspace {})", r.id, r.workspace_id))
            .collect(),
        status,
        daemon_json,
        disk,
        notice,
        error,
    })
}

async fn detail(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let m = get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    Ok(detail_page(&st, user, &a, &m, None, None)
        .await?
        .into_response())
}

/// Token set the "Claude token" form writes.
pub const CLAUDE_TOKEN_SET: &str = "claude";
/// Variable Claude Code reads a `claude setup-token` token from.
pub const CLAUDE_TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// A `claude setup-token` token (`sk-ant-oat01-…`); whitespace from copying out of a terminal
/// (line wraps) is removed.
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

/// Adds a token set to the machine's `envFrom` (kept sorted, no duplicates).
pub fn with_token_set(spec: &MachineSpec, set: &str) -> MachineSpec {
    let mut spec = spec.clone();
    let name = crate::secrets::token_copy_name(set);
    if !spec.env_from.iter().any(|e| e.secret_ref.name == name) {
        spec.env_from.push(api::machine::EnvFromSecret {
            secret_ref: api::LocalRef { name },
        });
        spec.env_from
            .sort_by(|a, b| a.secret_ref.name.cmp(&b.secret_ref.name));
    }
    spec
}

#[derive(Deserialize)]
struct ClaudeTokenForm {
    csrf: String,
    token: String,
}

/// `claude setup-token` only prints a token: store it as token set `claude`
/// (`CLAUDE_CODE_OAUTH_TOKEN`) and attach the set to this machine in one step.
async fn claude_token(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<ClaudeTokenForm>,
) -> Result<Response, AppError> {
    csrf_check(&user, &f.csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let m = get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    let Some(token) = clean_claude_token(&f.token) else {
        let e = "That is not a Claude token: paste the sk-ant-… value that `claude setup-token` printed.";
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            detail_page(&st, user, &a, &m, None, Some(e.into())).await?,
        )
            .into_response());
    };
    let acc = a.name_any();
    let secret_name = crate::secrets::token_secret_name(&acc, CLAUDE_TOKEN_SET);
    let mut vars = crate::secrets::api_(&st)
        .get_opt(&secret_name)
        .await
        .map_err(AppError::kube)?
        .map(|s| crate::secrets::secret_strings(&s))
        .unwrap_or_default();
    vars.insert(CLAUDE_TOKEN_VAR.into(), token);
    let secret = crate::secrets::token_secret(&acc, CLAUDE_TOKEN_SET, &vars);
    crate::secrets::api_(&st)
        .patch(&secret_name, &crate::secrets::ssa(), &Patch::Apply(&secret))
        .await
        .map_err(AppError::kube)?;
    st.0.audit
        .record(crate::audit::Audit::event(
            &user,
            "token.save",
            &format!("{acc}/{CLAUDE_TOKEN_SET}"),
            CLAUDE_TOKEN_VAR,
        ))
        .await;
    let spec = with_token_set(&m.spec, CLAUDE_TOKEN_SET);
    let attached = spec != m.spec;
    if attached {
        Api::<Machine>::namespaced(st.0.kube.clone(), &ns(&a))
            .patch(&name, &ssa(), &Patch::Apply(&Machine::new(&name, spec)))
            .await
            .map_err(AppError::kube)?;
        audit(
            &st,
            &user,
            "machine.update",
            &a,
            &name,
            "envFrom token-claude",
        )
        .await;
    }
    let m = get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    let notice = if attached {
        "Claude token saved as token set \"claude\" and attached to this machine; it restarts per its update policy (use Apply now to restart at once)."
    } else {
        "Claude token updated; the machine uses it after its next restart (pause and resume it to restart now)."
    };
    Ok(detail_page(&st, user, &a, &m, Some(notice.into()), None)
        .await?
        .into_response())
}

/// Upload into the agent's home (e.g. a CLI credentials file); forwarded to fleet-agent.
async fn upload(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    mut form: axum::extract::Multipart,
) -> Result<Response, AppError> {
    let (mut csrf, mut path, mut data) = (String::new(), String::new(), None);
    while let Ok(Some(field)) = form.next_field().await {
        match field.name() {
            Some("csrf") => csrf = field.text().await.unwrap_or_default(),
            Some("path") => path = field.text().await.unwrap_or_default(),
            Some("file") => {
                let file_name = field.file_name().map(String::from);
                let bytes = field.bytes().await.map_err(|_| {
                    AppError(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "file too large (max 1 MiB)".into(),
                    )
                })?;
                data = Some((file_name, bytes.to_vec()));
            }
            _ => {}
        }
    }
    csrf_check(&user, &csrf)?;
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let m = get_machine(&st, &a, &name).await?.ok_or_else(not_found)?;
    let Some((file_name, bytes)) = data else {
        return Ok(
            detail_page(&st, user, &a, &m, None, Some("Choose a file.".into()))
                .await?
                .into_response(),
        );
    };
    let path = match path.trim() {
        "" => file_name.unwrap_or_default(),
        p => p.to_string(),
    };
    let result = if bytes.len() > 1024 * 1024 {
        Err("file too large (max 1 MiB)".to_string())
    } else {
        st.0.agent_upload(&ns(&a), &name, &path, bytes).await
    };
    let outcome = if result.is_ok() {
        path.clone()
    } else {
        format!("{path} (failed)")
    };
    audit(&st, &user, "machine.upload", &a, &name, &outcome).await;
    let (notice, error) = match result {
        Ok(()) => (Some(format!("Saved ~/{path}.")), None),
        Err(e) => (None, Some(format!("Upload failed: {e}"))),
    };
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    Ok((status, detail_page(&st, user, &a, &m, notice, error).await?).into_response())
}
