//! `MachineProfile`: image and pod settings of machines. Declarative only: admins manage them as
//! Kubernetes resources in `fleet-system` (kubectl / GitOps); every account may use every profile and
//! the portal shows them read-only. Profiles in other namespaces are ignored.

use std::collections::BTreeMap;

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::common::LocalRef;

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
    #[serde(default)]
    pub sandbox: SandboxMode,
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

/// `AGENT_SANDBOX` of the image (bubblewrap per task).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SandboxMode {
    #[default]
    Required,
    On,
    Off,
}

impl SandboxMode {
    pub fn as_env(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::On => "on",
            Self::Off => "off",
        }
    }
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
    let class = runtime_class(profile, cfg);
    if profile.docker.enabled && !cfg.machine_kata_runtime_classes.contains(&class) {
        return Err(format!(
            "Docker needs a Kata runtime class ({}), not {class:?}",
            cfg.machine_kata_runtime_classes.join(", ")
        ));
    }
    Ok(())
}

/// Runtime class of a profile's machines (profile value or `FLEET_MACHINE_RUNTIME_CLASS`).
pub fn runtime_class(profile: &MachineProfileSpec, cfg: &crate::Config) -> String {
    profile
        .runtime_class_name
        .clone()
        .unwrap_or_else(|| cfg.machine_runtime_class.clone())
}
