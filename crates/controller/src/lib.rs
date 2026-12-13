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
}
