//! `MachineProfile`: everything a machine runs with — image, VM, Docker, CLIs, parallel tasks,
//! CPU/memory and volume sizes. Declarative only: admins manage them as Kubernetes resources in
//! `fleet-system` (kubectl / GitOps); every account may use every profile and the portal shows them
//! read-only. Profiles in other namespaces are ignored. A user only picks a profile for a machine.

use std::collections::BTreeMap;

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::common::LocalRef;
use crate::machine::{MachineResources, MachineStorage};

#[derive(CustomResource, Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "fleet.niki-on-github.github.io",
    version = "v1alpha1",
    kind = "MachineProfile",
    namespaced,
    status = "MachineProfileStatus",
    shortname = "fmp",
    category = "fleet",
    printcolumn(name = "Image", type_ = "string", json_path = ".spec.image"),
    printcolumn(name = "Valid", type_ = "boolean", json_path = ".status.valid")
)]
#[serde(rename_all = "camelCase")]
pub struct MachineProfileSpec {
    /// Machine image.
    pub image: String,
    /// Empty: `FLEET_MACHINE_RUNTIME_CLASS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_class_name: Option<String>,
    #[serde(default)]
    pub docker: DockerSettings,
    /// Extra environment of the machine container.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Config files mounted into the machine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ProfileFile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_selector: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tolerations: Vec<Toleration>,
    /// NetworkPolicy egress presets (P4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<String>,
    /// CLIs the daemon offers (`claude`, `codex`, `opencode`, `pi`, `omp`); empty: all CLIs of the
    /// image.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clis: Vec<String>,
    /// Tasks one machine runs in parallel; empty: `FLEET_DEFAULT_MAX_CONCURRENT_TASKS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_tasks: Option<u32>,
    /// CPU/memory of the machine pod; empty fields: `FLEET_DEFAULT_MACHINE_{CPU,MEMORY}_*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<MachineResources>,
    /// Volume sizes; empty fields: `FLEET_STORAGE_*_SIZE`. Volumes grow when the size is raised
    /// (if the storage class allows expansion) and are never shrunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<MachineStorage>,
    /// One line shown in the portal's profile list and machine form.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Reserved (all profiles are available to every account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharing: Option<ProfileSharing>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DockerSettings {
    /// Rootful `dockerd` inside the VM; needs a Kata runtime class.
    #[serde(default = "yes")]
    pub enabled: bool,
}

impl Default for DockerSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileFile {
    pub config_map_ref: LocalRef,
    /// Absolute path in the machine, e.g. `/home/agent/.pi/agent/models.json`.
    pub path: String,
    /// Key in the ConfigMap; empty: the file name of `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Toleration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toleration_seconds: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSharing {
    #[serde(default)]
    pub all_accounts: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineProfileStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Checks a profile before machines use it (profiles are admin-written, so only consistency).
pub fn validate(profile: &MachineProfileSpec, cfg: &crate::Config) -> Result<(), String> {
    if profile.image.trim().is_empty() {
        return Err("image is empty".into());
    }
    for c in &profile.clis {
        if !crate::KNOWN_CLIS.contains(&c.as_str()) {
            return Err(format!(
                "clis: unknown CLI {c:?} (known: {})",
                crate::KNOWN_CLIS.join(", ")
            ));
        }
    }
    if let Some(n) = profile.max_concurrent_tasks
        && !(1..=64).contains(&n)
    {
        return Err("maxConcurrentTasks: 1 to 64".into());
    }
    let r = profile.resources.clone().unwrap_or_default();
    for (field, value, max) in [
        ("resources.cpuRequest", &r.cpu_request, None),
        (
            "resources.cpuLimit",
            &r.cpu_limit,
            Some(&cfg.max_machine_cpu_limit),
        ),
        ("resources.memoryRequest", &r.memory_request, None),
        (
            "resources.memoryLimit",
            &r.memory_limit,
            Some(&cfg.max_machine_memory_limit),
        ),
    ] {
        check_quantity(field, value, max)?;
    }
    // Requests must fit under the effective limits (profile value or installation default),
    // otherwise Kubernetes rejects the pod while the controller keeps the profile applied.
    let eff = effective(profile, cfg);
    for (what, request, limit) in [
        ("cpu", &eff.cpu_request, &eff.cpu_limit),
        ("memory", &eff.memory_request, &eff.memory_limit),
    ] {
        if let (Some(req), Some(lim)) = (
            crate::config::parse_quantity(request),
            crate::config::parse_quantity(limit),
        ) && req > lim
        {
            return Err(format!(
                "resources.{what}Request {request} is above resources.{what}Limit {limit}"
            ));
        }
    }
    let st = profile.storage.clone().unwrap_or_default();
    for (field, value, max) in [
        ("storage.home", &st.home, None),
        ("storage.data", &st.data, Some(&cfg.max_storage_data_size)),
        ("storage.docker", &st.docker, None),
    ] {
        check_quantity(field, value, max)?;
    }
    let class = runtime_class(profile, cfg);
    if profile.docker.enabled && !cfg.machine_kata_runtime_classes.contains(&class) {
        return Err(format!(
            "Docker needs a Kata runtime class ({}), not {class:?}",
            cfg.machine_kata_runtime_classes.join(", ")
        ));
    }
    Ok(())
}

fn check_quantity(field: &str, value: &Option<String>, max: Option<&String>) -> Result<(), String> {
    let Some(v) = value else { return Ok(()) };
    let Some(n) = crate::config::parse_quantity(v) else {
        return Err(format!(
            "{field}: {v:?} is not a quantity like 4, 500m, 16Gi"
        ));
    };
    if let Some(max) = max
        && crate::config::parse_quantity(max).is_some_and(|m| n > m)
    {
        return Err(format!(
            "{field}: {v} is above the installation maximum {max}"
        ));
    }
    Ok(())
}

/// Effective settings of a profile's machines (profile value or installation default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effective {
    pub clis: Vec<String>,
    pub max_concurrent_tasks: u32,
    pub cpu_request: String,
    pub cpu_limit: String,
    pub memory_request: String,
    pub memory_limit: String,
    pub home_size: String,
    pub data_size: String,
    pub docker_size: String,
}

pub fn effective(profile: &MachineProfileSpec, cfg: &crate::Config) -> Effective {
    let r = profile.resources.clone().unwrap_or_default();
    let s = profile.storage.clone().unwrap_or_default();
    let or = |v: Option<String>, d: &String| v.unwrap_or_else(|| d.clone());
    Effective {
        clis: profile.clis.clone(),
        max_concurrent_tasks: profile
            .max_concurrent_tasks
            .unwrap_or(cfg.default_max_concurrent_tasks),
        cpu_request: or(r.cpu_request, &cfg.default_machine_cpu_request),
        cpu_limit: or(r.cpu_limit, &cfg.default_machine_cpu_limit),
        memory_request: or(r.memory_request, &cfg.default_machine_memory_request),
        memory_limit: or(r.memory_limit, &cfg.default_machine_memory_limit),
        home_size: or(s.home, &cfg.storage_home_size),
        data_size: or(s.data, &cfg.storage_data_size),
        docker_size: or(s.docker, &cfg.storage_docker_size),
    }
}

/// Runtime class of a profile's machines (profile value or `FLEET_MACHINE_RUNTIME_CLASS`).
pub fn runtime_class(profile: &MachineProfileSpec, cfg: &crate::Config) -> String {
    profile
        .runtime_class_name
        .clone()
        .unwrap_or_else(|| cfg.machine_runtime_class.clone())
}
