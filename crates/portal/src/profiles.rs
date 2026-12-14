//! Machine profiles page (read-only). Profiles are declarative: admins manage `MachineProfile`
//! resources in `fleet-system` with kubectl / GitOps; every account may use every profile. The
//! portal never writes them; it lists them with their settings, validation result and usage.

use std::collections::BTreeMap;

use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use api::{Account, Machine, MachineProfile, SYSTEM_NAMESPACE};

use crate::session::{Session, User};
use crate::{AppError, AppState, page};

pub fn routes() -> Router<AppState> {
    Router::new().route("/profiles", get(list))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileRow {
    pub name: String,
    pub description: String,
    pub image: String,
    pub runtime_class: String,
    pub docker: bool,
    pub sandbox: String,
    pub env: Vec<String>,
    /// CLIs offered to the daemon; empty = all of the image.
    pub clis: Vec<String>,
    pub max_concurrent_tasks: u32,
    /// `2 / 8 CPU · 4Gi / 16Gi` (request / limit).
    pub resources: String,
    /// `home 5Gi · data 100Gi · docker 50Gi`.
    pub storage: String,
    /// `key=value` node selector terms and toleration count, for admins.
    pub placement: Vec<String>,
    /// `Err(reason)` when machines cannot use the profile.
    pub valid: Result<(), String>,
    /// Machines of the viewer's account that use it.
    pub used_by: Vec<String>,
}

pub fn row(p: &MachineProfile, cfg: &api::Config) -> ProfileRow {
    let s = &p.spec;
    let mut placement: Vec<String> = s
        .node_selector
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    if !s.tolerations.is_empty() {
        placement.push(format!("{} toleration(s)", s.tolerations.len()));
    }
    let e = api::profile::effective(s, cfg);
    ProfileRow {
        clis: e.clis.clone(),
        max_concurrent_tasks: e.max_concurrent_tasks,
        resources: format!(
            "{} / {} CPU · {} / {} memory (request / limit)",
            e.cpu_request, e.cpu_limit, e.memory_request, e.memory_limit
        ),
        storage: if s.docker.enabled {
            format!(
                "home {} · data {} · docker {}",
                e.home_size, e.data_size, e.docker_size
            )
        } else {
            format!("home {} · data {}", e.home_size, e.data_size)
        },
        name: p.name_any(),
        description: s.description.clone(),
        image: s.image.clone(),
        runtime_class: api::profile::runtime_class(s, cfg),
        docker: s.docker.enabled,
        sandbox: s.sandbox.as_env().into(),
        env: s.env.keys().cloned().collect(),
        placement,
        valid: api::profile::validate(s, cfg),
        used_by: vec![],
    }
}

/// All profiles (sorted), as machine forms offer them.
pub async fn shared(st: &AppState) -> Result<Vec<MachineProfile>, AppError> {
    let mut items = Api::<MachineProfile>::namespaced(st.0.kube.clone(), SYSTEM_NAMESPACE)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items;
    items.sort_by_key(|p| p.name_any());
    Ok(items)
}

/// Example a new installation can apply (shown when there are no profiles yet).
pub fn example_yaml(cfg: &api::Config) -> String {
    format!(
        "apiVersion: fleet.niki-on-github.github.io/v1alpha1\n\
         kind: MachineProfile\n\
         metadata:\n  name: default\n  namespace: {SYSTEM_NAMESPACE}\n\
         spec:\n  description: Standard machine with Docker\n  image: {}\n  \
         docker: {{enabled: true}}\n  sandbox: required\n  \
         maxConcurrentTasks: 4\n  \
         resources: {{cpuLimit: \"8\", memoryLimit: 16Gi}}\n  \
         storage: {{data: 100Gi}}\n",
        cfg.machine_image
    )
}

#[derive(Template)]
#[template(path = "profiles.html")]
struct ListPage {
    csrf: Option<String>,
    user: Session,
    profiles: Vec<ProfileRow>,
    example: String,
}

async fn account(st: &AppState, user: &Session) -> Result<Result<Account, Response>, AppError> {
    Ok(st
        .0
        .account_of(user)
        .await?
        .ok_or_else(|| Redirect::to("/account").into_response()))
}

async fn list(State(st): State<AppState>, User(user): User) -> Result<Response, AppError> {
    let a = match account(&st, &user).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let ns = api::account_namespace(&a.name_any());
    let mut used: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for m in Api::<Machine>::namespaced(st.0.kube.clone(), &ns)
        .list(&ListParams::default())
        .await
        .map_err(AppError::kube)?
        .items
    {
        used.entry(m.spec.profile.clone())
            .or_default()
            .push(m.name_any());
    }
    let profiles = shared(&st)
        .await?
        .iter()
        .map(|p| {
            let mut r = row(p, &st.0.config);
            r.used_by = used.remove(&r.name).unwrap_or_default();
            r
        })
        .collect();
    Ok(page(ListPage {
        csrf: Some(user.csrf.clone()),
        user,
        profiles,
        example: example_yaml(&st.0.config),
    })?
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> api::Config {
        api::Config::from_vars([("FLEET_MULTICA_SERVER_URL", "http://m")]).unwrap()
    }

    fn profile(yaml: &str) -> MachineProfile {
        let mut p = MachineProfile::new("p", serde_yaml::from_str(yaml).unwrap());
        p.metadata.namespace = Some(SYSTEM_NAMESPACE.into());
        p
    }

    #[test]
    fn rows_show_settings_and_validity() {
        let r = row(
            &profile(
                "image: img:1\ndescription: GPU box\nenv: {A: b}\nnodeSelector: {gpu: 'true'}\ntolerations: [{key: gpu}]",
            ),
            &cfg(),
        );
        assert_eq!(r.description, "GPU box");
        assert_eq!(r.runtime_class, "kata-qemu");
        assert_eq!(r.env, ["A"]);
        assert_eq!(r.max_concurrent_tasks, 4);
        assert!(r.storage.contains("data 100Gi"), "{}", r.storage);
        assert_eq!(r.placement, ["gpu=true", "1 toleration(s)"]);
        assert!(r.valid.is_ok());
        let bad = row(&profile("image: img:1\nruntimeClassName: runc"), &cfg());
        assert!(bad.valid.unwrap_err().contains("Kata"));
    }

    #[test]
    fn example_is_a_valid_profile() {
        let v: serde_yaml::Value = serde_yaml::from_str(&example_yaml(&cfg())).unwrap();
        let spec: api::MachineProfileSpec = serde_yaml::from_value(v["spec"].clone()).unwrap();
        assert!(api::profile::validate(&spec, &cfg()).is_ok());
    }
}
