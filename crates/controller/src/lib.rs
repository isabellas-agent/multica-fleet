//! multica-fleet controller: reconciles `Account`, `Machine` and `MachineProfile`.

pub mod account;
pub mod account_controller;
pub mod machine;
pub mod machine_controller;
pub mod machine_state;

/// Shared state of the reconcile loops.
pub struct Ctx {
    pub client: kube::Client,
    pub config: api::Config,
    /// HTTP client for the machines' fleet-agents.
    pub http: reqwest::Client,
    /// Installation key for fleet-agent tokens (`api::agent_token`).
    pub agent_key: Vec<u8>,
}

/// Shared controller settings: a short debounce collapses event bursts (object creation, own
/// status writes, owned objects) into one reconcile.
pub fn controller_config() -> kube::runtime::controller::Config {
    kube::runtime::controller::Config::default().debounce(std::time::Duration::from_secs(1))
}
