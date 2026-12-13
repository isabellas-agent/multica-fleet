//! CRD types (`Account`, `Machine`, `MachineProfile`) and shared installation config of multica-fleet.
// clippy reads the repeated `printcolumn(type_ = ...)` arguments of `#[kube]` as duplicated attributes
#![allow(clippy::duplicated_attributes)]

pub mod account;
pub mod common;
pub mod config;
pub mod machine;
pub mod profile;

pub use account::{Account, AccountSpec, AccountStatus};
pub use common::*;
pub use config::Config;
pub use machine::{Machine, MachinePhase, MachineSpec, MachineStatus, UpdatePolicy};
pub use profile::{MachineProfile, MachineProfileSpec, SandboxMode};

use kube::CustomResourceExt;

/// All CRDs as one multi-document YAML (used by `crdgen` and the Helm chart).
pub fn crds_yaml() -> String {
    [Account::crd(), Machine::crd(), MachineProfile::crd()]
        .iter()
        .map(|crd| serde_yaml::to_string(crd).expect("CRD serializes"))
        .collect::<Vec<_>>()
        .join("---\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crd_names_and_scopes() {
        let a = Account::crd();
        assert_eq!(
            a.metadata.name.as_deref(),
            Some("accounts.fleet.niki-on-github.github.io")
        );
        assert_eq!(a.spec.scope, "Cluster");
        assert_eq!(Machine::crd().spec.scope, "Namespaced");
        assert_eq!(MachineProfile::crd().spec.scope, "Namespaced");
        assert_eq!(MachineProfile::crd().spec.names.plural, "machineprofiles");
        for crd in [Account::crd(), Machine::crd(), MachineProfile::crd()] {
            assert_eq!(crd.spec.group, GROUP);
            assert_eq!(crd.spec.versions[0].name, VERSION);
            assert!(
                crd.spec.versions[0]
                    .subresources
                    .as_ref()
                    .unwrap()
                    .status
                    .is_some()
            );
        }
    }

    #[test]
    fn crds_yaml_has_three_documents() {
        let docs = crds_yaml();
        assert_eq!(docs.matches("kind: CustomResourceDefinition").count(), 3);
    }

    // The examples from the plan (main.typ, Custom resources) must parse.
    #[test]
    fn plan_examples_parse() {
        let account: Account = serde_yaml::from_str(
            r#"
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: Account
metadata: {name: alice}
spec:
  owner: {issuer: "https://id.example/oauth2/openid/multica-fleet", subject: "4b1c", email: "a@example"}
  multica: {userID: "8e0f", keySecretRef: {namespace: fleet-system, name: account-alice-key}}
  limits: {maxMachines: 3}
  shell: {enabled: false}
  retention:
    taskDirs: {completed: 14d, artifacts: 12h, idleChat: 7d}
status:
  namespace: fleet-alice
  conditions: [{type: Ready, status: "True"}]
"#,
        )
        .unwrap();
        assert_eq!(account.spec.multica.user_id, "8e0f");
        assert_eq!(account.spec.limits.unwrap().max_machines, Some(3));
        let ret = account.spec.retention.unwrap().task_dirs.unwrap();
        assert_eq!(ret.idle_chat.as_deref(), Some("7d"));

        let machine: Machine = serde_yaml::from_str(
            r#"
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: Machine
metadata: {name: web, namespace: fleet-alice}
spec:
  displayName: "alice · web"
  profile: default
  clis: [claude, codex, opencode, pi, omp]
  maxConcurrentTasks: 4
  resources: {}
  storage: {home: 5Gi, data: 100Gi, docker: 50Gi}
  envFrom: [{secretRef: {name: tokens}}]
  paused: false
  update: {policy: whenIdle}
status:
  phase: Online
  node: supermicro-k3s
  runtimes: [{provider: claude, id: "x"}]
  activeTasks: 1
  pendingChanges: [image]
"#,
        )
        .unwrap();
        assert_eq!(machine.spec.update.unwrap().policy, UpdatePolicy::WhenIdle);
        assert_eq!(machine.spec.env_from[0].secret_ref.name, "tokens");
        assert_eq!(machine.status.unwrap().phase, MachinePhase::Online);

        let profile: MachineProfile = serde_yaml::from_str(
            r#"
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: MachineProfile
metadata: {name: default, namespace: fleet-system}
spec:
  image: ghcr.io/niki-on-github/multica-fleet-machine:v0.15.0-2026.12.1
  runtimeClassName: kata-qemu
  docker: {enabled: true}
  sandbox: required
  env: {CLAUDE_CODE_AUTO_COMPACT_WINDOW: "460000"}
  files:
    - {configMapRef: {name: pi-models}, path: /home/agent/.pi/agent/models.json}
  nodeSelector: {}
  tolerations: []
  egress: [llm-gateway, git, caches]
  sharing: {allAccounts: true}
"#,
        )
        .unwrap();
        assert_eq!(profile.spec.sandbox, SandboxMode::Required);
        assert!(profile.spec.sharing.unwrap().all_accounts);
    }

    #[test]
    fn machine_defaults() {
        let m: MachineSpec = serde_json::from_str(r#"{"displayName": "x"}"#).unwrap();
        assert_eq!(m.profile, "default");
        assert!(!m.paused);
        let p: MachineProfileSpec = serde_json::from_str(r#"{"image": "i"}"#).unwrap();
        assert!(p.docker.enabled);
        assert_eq!(p.sandbox, SandboxMode::Required);
    }
}

#[cfg(test)]
mod chart_tests {
    /// The chart's CRDs are generated: `cargo run -p api --bin crdgen > charts/multica-fleet/crds/crds.yaml`.
    #[test]
    fn chart_crds_up_to_date() {
        let file = include_str!("../../../charts/multica-fleet/crds/crds.yaml");
        assert!(
            file == super::crds_yaml(),
            "charts/multica-fleet/crds/crds.yaml is stale: run crdgen"
        );
    }
}
