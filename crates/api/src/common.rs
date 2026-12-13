//! Types shared by the custom resources.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// API group of all multica-fleet resources (plan: Names).
pub const GROUP: &str = "fleet.niki-on-github.github.io";
/// API version of all multica-fleet resources.
pub const VERSION: &str = "v1alpha1";
/// Label on `fleet-<user>` namespaces and owned objects, value = account name.
pub const ACCOUNT_LABEL: &str = "fleet.niki-on-github.github.io/account";
/// Label on machine-owned objects, value = machine name.
pub const MACHINE_LABEL: &str = "fleet.niki-on-github.github.io/machine";
/// Namespace of the installation (portal, controller, key Secrets, shared profiles).
pub const SYSTEM_NAMESPACE: &str = "fleet-system";

/// Namespace of an account's machines.
pub fn account_namespace(account: &str) -> String {
    format!("fleet-{account}")
}

/// Reference to a Secret in a given namespace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamespacedSecretRef {
    pub namespace: String,
    pub name: String,
}

/// Reference to an object in the same namespace.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LocalRef {
    pub name: String,
}

/// Status condition (subset of `metav1.Condition`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    /// e.g. `Ready`
    #[serde(rename = "type")]
    pub type_: String,
    /// `True`, `False` or `Unknown`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// RFC 3339 time of the last status change
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transition_time: Option<String>,
}

impl Condition {
    pub fn new(type_: &str, ok: bool, reason: &str, message: impl Into<String>) -> Self {
        Self {
            type_: type_.into(),
            status: if ok { "True" } else { "False" }.into(),
            reason: Some(reason.into()),
            message: Some(message.into()),
            last_transition_time: None,
        }
    }
}
