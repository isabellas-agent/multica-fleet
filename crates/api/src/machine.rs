//! `Machine`: one Multica machine = one 1-replica StatefulSet, namespaced `fleet-<user>`.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::common::{Condition, LocalRef};

#[derive(CustomResource, Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "fleet.niki-on-github.github.io",
    version = "v1alpha1",
    kind = "Machine",
    namespaced,
    status = "MachineStatus",
    shortname = "fm",
    category = "fleet",
    printcolumn(name = "Phase", type_ = "string", json_path = ".status.phase"),
    printcolumn(name = "Tasks", type_ = "integer", json_path = ".status.activeTasks"),
    printcolumn(name = "Node", type_ = "string", json_path = ".status.node"),
    printcolumn(
        name = "Paused",
        type_ = "boolean",
        json_path = ".spec.paused",
        priority = 1
    ),
    printcolumn(
        name = "Image",
        type_ = "string",
        json_path = ".status.image",
        priority = 1
    )
)]
#[serde(rename_all = "camelCase")]
pub struct MachineSpec {
    /// Runtime name in Multica (`MULTICA_AGENT_RUNTIME_NAME`).
    pub display_name: String,
    /// `MachineProfile` name: own (this namespace) or shared (`fleet-system`).
    #[serde(default = "default_profile")]
    pub profile: String,
    /// CLIs the daemon offers; empty: all CLIs of the image.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clis: Vec<String>,
    /// Empty: `FLEET_DEFAULT_MAX_CONCURRENT_TASKS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_tasks: Option<u32>,
    /// Empty fields: `FLEET_DEFAULT_MACHINE_{CPU,MEMORY}_{REQUEST,LIMIT}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<MachineResources>,
    /// Empty fields: `FLEET_STORAGE_*_SIZE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<MachineStorage>,
    /// Secrets of the account passed as environment (tokens, API keys).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_from: Vec<EnvFromSecret>,
    /// `true`: 0 replicas, runtimes offline, volumes kept.
    #[serde(default)]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateSettings>,
}

fn default_profile() -> String {
    "default".into()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineResources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
}

/// Volume sizes (quantities like `100Gi`). Growing works if the storage class allows expansion.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineStorage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EnvFromSecret {
    pub secret_ref: LocalRef,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettings {
    #[serde(default)]
    pub policy: UpdatePolicy,
}

/// Annotation set by the portal's "apply now": the pending update is applied like policy `now`
/// once; the controller removes it after applying (or when nothing is pending).
pub const APPLY_NOW_ANNOTATION: &str = "fleet.niki-on-github.github.io/apply-now";

/// Set on the volumes of a deleted machine when they are kept (`storage-reclaim-policy: Retain`):
/// RFC 3339 time of the release, so the retention sweep knows when to delete them and the portal
/// can show them with their expiry.
pub const RELEASED_ANNOTATION: &str = "fleet.niki-on-github.github.io/released-at";
/// Label next to [`RELEASED_ANNOTATION`], so the sweep and the portal can list kept volumes cheaply.
pub const RELEASED_LABEL: &str = "fleet.niki-on-github.github.io/released";
/// Volume suffix → the machine name it belonged to (`web-home` → `web`).
pub const VOLUMES: [&str; 3] = ["home", "data", "docker"];

/// Machine name of a volume claim (`<machine>-home`, `-data`, `-docker`).
pub fn machine_of_pvc(claim: &str) -> Option<&str> {
    claim.rsplit_once('-').and_then(|(machine, volume)| {
        VOLUMES
            .contains(&volume)
            .then_some(machine)
            .filter(|m| !m.is_empty())
    })
}

/// When a change that needs a new pod is applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum UpdatePolicy {
    /// Wait until no task runs (at most `FLEET_MACHINE_UPDATE_WAIT`), then drain and restart.
    #[default]
    WhenIdle,
    /// Drain and restart right away.
    Now,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum MachinePhase {
    #[default]
    Pending,
    Starting,
    Online,
    UpdatePending,
    Draining,
    Restarting,
    Paused,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRef {
    /// CLI provider (`claude`, `codex`, ...); empty until looked up in Multica.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    /// Multica runtime ID, as reported by the daemon's `/health`.
    pub id: String,
    /// Multica workspace the runtime is registered in.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineStatus {
    #[serde(default)]
    pub phase: MachinePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtimes: Vec<RuntimeRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tasks: Option<u32>,
    /// What a pending restart would change, e.g. `image`, `resources`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_changes: Vec<String>,
    /// Hash of the applied pod template inputs (detects pending changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_hash: Option<String>,
    /// RFC 3339 time since when an update waits for the machine to become idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_waiting_since: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
}
