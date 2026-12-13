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

use api::{Account, Machine, MachineProfile, MachineProfileSpec, SYSTEM_NAMESPACE, SandboxMode};
use k8s_openapi::api::core::v1::Node;

use crate::audit::{Audit, Event};
use crate::machines::Row;
use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/admin", get(overview))
        .route("/admin/accounts/{name}", post(account_settings))
        .route("/admin/machines/{ns}/{name}/{action}", post(machine_action))
        .route("/admin/profiles/new", get(profile_new).post(profile_create))
        .route(
            "/admin/profiles/{name}/edit",
            get(profile_edit).post(profile_update),
        )
        .route("/admin/profiles/{name}/delete", post(profile_delete))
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
    profiles: Vec<crate::profiles::ProfileRow>,
    nodes: Vec<NodeRow>,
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
    let mut shared = Api::<MachineProfile>::namespaced(kube.clone(), SYSTEM_NAMESPACE)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    shared.sort_by_key(|p| p.name_any());
    let nodes = Api::<Node>::all(kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    let nodes = capacity(&nodes, &machines, &st.0.config);
    Ok(page(AdminPage {
        csrf: Some(user.csrf.clone()),
        user,
        accounts: account_rows,
        machines: machine_rows,
        events,
        profiles: shared.iter().map(crate::profiles::row).collect(),
        nodes,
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

// ------------------------------------------------------------------ capacity

/// CPU quantity in millicores (`500m`, `2`, `1.5`).
pub fn cpu_millis(q: &str) -> Option<u64> {
    let q = q.trim();
    match q.strip_suffix('m') {
        Some(m) => m.parse().ok(),
        None => q.parse::<f64>().ok().map(|c| (c * 1000.0).round() as u64),
    }
}

/// Memory quantity in bytes (`16Gi`, `512Mi`, `1G`, `1000`).
pub fn mem_bytes(q: &str) -> Option<u64> {
    let q = q.trim();
    let split = q.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(q.len());
    let (n, unit) = q.split_at(split);
    let n: f64 = n.parse().ok()?;
    let mul: f64 = match unit {
        "" => 1.0,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "Ki" => 1024.0,
        "Mi" => 1024f64.powi(2),
        "Gi" => 1024f64.powi(3),
        "Ti" => 1024f64.powi(4),
        _ => return None,
    };
    Some((n * mul).round() as u64)
}

pub struct NodeRow {
    pub name: String,
    pub machines: usize,
    pub cpu: String,
    pub memory: String,
}

fn gib(b: u64) -> String {
    format!("{:.0} GiB", b as f64 / 1024f64.powi(3))
}

/// Per node: machines on it and their requests vs. the node's allocatable resources.
pub fn capacity(nodes: &[Node], machines: &[Machine], cfg: &api::Config) -> Vec<NodeRow> {
    let mut rows: Vec<NodeRow> = nodes
        .iter()
        .map(|n| {
            let name = n.name_any();
            let alloc = n
                .status
                .as_ref()
                .and_then(|s| s.allocatable.clone())
                .unwrap_or_default();
            let on: Vec<&Machine> = machines
                .iter()
                .filter(|m| {
                    m.status.as_ref().and_then(|s| s.node.as_deref()) == Some(name.as_str())
                })
                .collect();
            let (mut cpu, mut mem) = (0u64, 0u64);
            for m in &on {
                let r = m.spec.resources.clone().unwrap_or_default();
                cpu += cpu_millis(
                    r.cpu_request
                        .as_deref()
                        .unwrap_or(&cfg.default_machine_cpu_request),
                )
                .unwrap_or(0);
                mem += mem_bytes(
                    r.memory_request
                        .as_deref()
                        .unwrap_or(&cfg.default_machine_memory_request),
                )
                .unwrap_or(0);
            }
            let a_cpu = alloc.get("cpu").and_then(|q| cpu_millis(&q.0)).unwrap_or(0);
            let a_mem = alloc
                .get("memory")
                .and_then(|q| mem_bytes(&q.0))
                .unwrap_or(0);
            NodeRow {
                name,
                machines: on.len(),
                cpu: format!("{:.1} / {:.1}", cpu as f64 / 1000.0, a_cpu as f64 / 1000.0),
                memory: format!("{} / {}", gib(mem), gib(a_mem)),
            }
        })
        .collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

// ------------------------------------------------------------------ shared profiles

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SharedForm {
    pub csrf: String,
    #[serde(default)]
    pub name: String,
    pub image: String,
    #[serde(default)]
    pub docker: Option<String>,
    pub sandbox: String,
    #[serde(default)]
    pub env: String,
    #[serde(default)]
    pub runtime_class: String,
    /// `key=value` lines
    #[serde(default)]
    pub node_selector: String,
}

pub fn shared_spec(
    f: &SharedForm,
    current: Option<&MachineProfileSpec>,
    cfg: &api::Config,
) -> Result<MachineProfileSpec, String> {
    let mut spec = current.cloned().unwrap_or_default();
    spec.image = f.image.trim().to_string();
    if spec.image.is_empty() {
        return Err("Image is required.".into());
    }
    spec.docker.enabled = f.docker.is_some();
    spec.sandbox = match f.sandbox.as_str() {
        "required" => SandboxMode::Required,
        "on" => SandboxMode::On,
        "off" => SandboxMode::Off,
        _ => return Err("Unknown sandbox mode.".into()),
    };
    spec.env = crate::secrets::parse_vars(&f.env, &Default::default(), true)?;
    spec.runtime_class_name = Some(f.runtime_class.trim().to_string()).filter(|s| !s.is_empty());
    let mut sel = std::collections::BTreeMap::new();
    for line in f
        .node_selector
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        let (k, v) = line
            .split_once('=')
            .ok_or_else(|| format!("Node selector: {line:?} is not key=value."))?;
        sel.insert(k.trim().to_string(), v.trim().to_string());
    }
    spec.node_selector = sel;
    api::profile::validate(&spec, true, cfg)?;
    Ok(spec)
}

#[derive(Template)]
#[template(path = "admin_profile.html")]
struct SharedPage {
    csrf: Option<String>,
    user: Session,
    form: SharedForm,
    editing: bool,
    error: Option<String>,
}

fn shared_page(
    user: Session,
    form: SharedForm,
    editing: bool,
    error: Option<String>,
) -> Result<Response, AppError> {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        page(SharedPage {
            csrf: Some(user.csrf.clone()),
            user,
            form,
            editing,
            error,
        })?,
    )
        .into_response())
}

fn shared_api(st: &AppState) -> Api<MachineProfile> {
    Api::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
}

async fn profile_new(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    require_admin(&user)?;
    let form = SharedForm {
        image: st.0.config.machine_image.clone(),
        sandbox: "required".into(),
        docker: Some("on".into()),
        ..Default::default()
    };
    shared_page(user, form, false, None)
}

async fn save_shared(
    st: &AppState,
    user: &Session,
    name: &str,
    spec: MachineProfileSpec,
    action: &str,
) -> Result<(), AppError> {
    shared_api(st)
        .patch(
            name,
            &PatchParams::apply(crate::account::MANAGER).force(),
            &Patch::Apply(&MachineProfile::new(name, spec)),
        )
        .await
        .map_err(AppError::kube)?;
    st.0.audit
        .record(Audit::event(
            user,
            action,
            &format!("{SYSTEM_NAMESPACE}/{name}"),
            "",
        ))
        .await;
    Ok(())
}

async fn profile_create(
    State(st): State<AppState>,
    User(user): User,
    Form(f): Form<SharedForm>,
) -> Result<Response, AppError> {
    require_admin(&user)?;
    csrf_check(&user, &f.csrf)?;
    let name = f.name.trim().to_string();
    let exists = shared_api(&st)
        .get_opt(&name)
        .await
        .map_err(AppError::kube)?
        .is_some();
    let spec = if !crate::secrets::valid_name(&name) {
        Err("Name: lowercase letters, digits and -, at most 30.".to_string())
    } else if exists {
        Err(format!("A shared profile named {name} exists already."))
    } else {
        shared_spec(&f, None, &st.0.config)
    };
    match spec {
        Ok(spec) => {
            save_shared(&st, &user, &name, spec, "admin.profile.create").await?;
            Ok(Redirect::to("/admin").into_response())
        }
        Err(e) => shared_page(user, f, false, Some(e)),
    }
}

async fn profile_edit(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
) -> Result<Response, AppError> {
    require_admin(&user)?;
    let p = shared_api(&st)
        .get_opt(&name)
        .await
        .map_err(AppError::kube)?
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such profile".into()))?;
    let lines = |m: &std::collections::BTreeMap<String, String>| {
        m.iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let form = SharedForm {
        csrf: String::new(),
        name,
        image: p.spec.image.clone(),
        docker: p.spec.docker.enabled.then(|| "on".into()),
        sandbox: p.spec.sandbox.as_env().into(),
        env: lines(&p.spec.env),
        runtime_class: p.spec.runtime_class_name.clone().unwrap_or_default(),
        node_selector: lines(&p.spec.node_selector),
    };
    shared_page(user, form, true, None)
}

async fn profile_update(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(mut f): Form<SharedForm>,
) -> Result<Response, AppError> {
    require_admin(&user)?;
    csrf_check(&user, &f.csrf)?;
    let p = shared_api(&st)
        .get_opt(&name)
        .await
        .map_err(AppError::kube)?
        .ok_or_else(|| AppError(StatusCode::NOT_FOUND, "no such profile".into()))?;
    f.name = name.clone();
    match shared_spec(&f, Some(&p.spec), &st.0.config) {
        Ok(spec) => {
            save_shared(&st, &user, &name, spec, "admin.profile.update").await?;
            Ok(Redirect::to("/admin").into_response())
        }
        Err(e) => shared_page(user, f, true, Some(e)),
    }
}

async fn profile_delete(
    State(st): State<AppState>,
    User(user): User,
    Path(name): Path<String>,
    Form(f): Form<CsrfOnly>,
) -> Result<Response, AppError> {
    require_admin(&user)?;
    csrf_check(&user, &f.csrf)?;
    // refused while any machine (in any account) uses it and has no own profile of that name
    let users: Vec<String> = Api::<Machine>::all(st.0.kube.clone())
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items
        .iter()
        .filter(|m| m.spec.profile == name)
        .map(|m| format!("{}/{}", m.namespace().unwrap_or_default(), m.name_any()))
        .collect();
    if !users.is_empty() {
        return Err(AppError(
            StatusCode::CONFLICT,
            format!("Profile {name} is used by: {}.", users.join(", ")),
        ));
    }
    match shared_api(&st)
        .delete(&name, &DeleteParams::default())
        .await
    {
        Ok(_) => {}
        Err(kube::Error::Api(e)) if e.code == 404 => {}
        Err(e) => return Err(AppError::kube(e)),
    }
    st.0.audit
        .record(Audit::event(
            &user,
            "admin.profile.delete",
            &format!("{SYSTEM_NAMESPACE}/{name}"),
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

    #[test]
    fn quantities() {
        assert_eq!(cpu_millis("500m"), Some(500));
        assert_eq!(cpu_millis("2"), Some(2000));
        assert_eq!(cpu_millis("1.5"), Some(1500));
        assert_eq!(mem_bytes("16Gi"), Some(16 * 1024u64.pow(3)));
        assert_eq!(mem_bytes("1G"), Some(1_000_000_000));
        assert_eq!(mem_bytes("64Mi"), Some(64 * 1024 * 1024));
        assert_eq!(mem_bytes("lots"), None);
    }

    #[test]
    fn capacity_sums_requests() {
        let cfg = api::Config::from_vars([("FLEET_MULTICA_SERVER_URL", "http://m")]).unwrap();
        let node: Node = serde_json::from_value(json!({
            "metadata": {"name": "n1"},
            "status": {"allocatable": {"cpu": "16", "memory": "64Gi"}}
        }))
        .unwrap();
        let m = |node: &str, cpu: Option<&str>| -> Machine {
            serde_json::from_value(json!({
                "apiVersion": "fleet.niki-on-github.github.io/v1alpha1", "kind": "Machine",
                "metadata": {"name": "m"},
                "spec": {"displayName": "m", "resources": {"cpuRequest": cpu}},
                "status": {"node": node}
            }))
            .unwrap()
        };
        let rows = capacity(
            &[node],
            &[m("n1", Some("2")), m("n1", None), m("n2", None)],
            &cfg,
        );
        assert_eq!(rows[0].machines, 2);
        assert_eq!(rows[0].cpu, "3.0 / 16.0"); // 2 + default request 1
        assert_eq!(rows[0].memory, "8 GiB / 64 GiB"); // 2 × default 4Gi
    }

    #[test]
    fn shared_profiles_allow_admin_fields() {
        let cfg = api::Config::from_vars([("FLEET_MULTICA_SERVER_URL", "http://m")]).unwrap();
        let f = SharedForm {
            image: "any/image:1".into(),
            sandbox: "on".into(),
            node_selector: "gpu=true\n".into(),
            runtime_class: "kata-qemu".into(),
            docker: Some("on".into()),
            ..Default::default()
        };
        let s = shared_spec(&f, None, &cfg).unwrap();
        assert_eq!(s.node_selector["gpu"], "true");
        assert_eq!(s.runtime_class_name.as_deref(), Some("kata-qemu"));
        let bad = SharedForm {
            runtime_class: "runc".into(),
            ..f.clone()
        };
        assert!(shared_spec(&bad, None, &cfg).unwrap_err().contains("Kata"));
        let bad = SharedForm {
            node_selector: "nope".into(),
            ..f
        };
        assert!(shared_spec(&bad, None, &cfg).is_err());
    }
}
