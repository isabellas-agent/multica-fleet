//! `MachineProfile`: image and pod settings of machines; own (`fleet-<user>`) or shared (`fleet-system`).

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
    /// Must be in `FLEET_MACHINE_IMAGES` for user profiles.
    pub image: String,
    /// Admin only. Empty: `FLEET_MACHINE_RUNTIME_CLASS`.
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
    /// Admin only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_selector: BTreeMap<String, String>,
    /// Admin only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tolerations: Vec<Toleration>,
    /// NetworkPolicy egress presets; beyond the defaults admin only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<String>,
    /// Shared profiles only.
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

/// Checks a profile before machines use it. `shared` = profile in `fleet-system` (written by admins);
/// user profiles may only use `FLEET_MACHINE_IMAGES` and no admin-only fields.
pub fn validate(
    profile: &MachineProfileSpec,
    shared: bool,
    cfg: &crate::Config,
) -> Result<(), String> {
    let class = runtime_class(profile, cfg);
    if profile.docker.enabled && !cfg.machine_kata_runtime_classes.contains(&class) {
        return Err(format!(
            "Docker needs a Kata runtime class ({}), not {class:?}",
            cfg.machine_kata_runtime_classes.join(", ")
        ));
    }
    if !shared {
        if !cfg.machine_images.contains(&profile.image) {
            return Err(format!(
                "image {:?} is not in FLEET_MACHINE_IMAGES",
                profile.image
            ));
        }
        if profile.runtime_class_name.is_some()
            || !profile.node_selector.is_empty()
            || !profile.tolerations.is_empty()
        {
            return Err("runtimeClassName, nodeSelector and tolerations are admin-only".into());
        }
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
