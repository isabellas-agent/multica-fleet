//! Desired objects of an `Account` (plan: Components, Onboarding, Security model).
//! Pure functions; the reconcile loop applies them with server-side apply.

use std::collections::BTreeMap;

use api::{ACCOUNT_LABEL, Account, Config, SYSTEM_NAMESPACE, account_namespace};
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{
    Namespace, ResourceQuota, ResourceQuotaSpec, Secret, ServiceAccount,
};
use k8s_openapi::api::networking::v1::{
    NetworkPolicy, NetworkPolicyEgressRule, NetworkPolicyIngressRule, NetworkPolicyPeer,
    NetworkPolicyPort, NetworkPolicySpec,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta, OwnerReference};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Resource;

/// Name of the copied key Secret in `fleet-<user>`; machines use it as `envFrom` (`MULTICA_TOKEN`).
pub const KEY_SECRET: &str = "multica-key";
/// Key of the personal access key in the source Secret in `fleet-system`.
pub const KEY_SOURCE_FIELD: &str = "token";
/// ServiceAccount of machine pods (no token mounted, no RBAC).
pub const MACHINE_SERVICE_ACCOUNT: &str = "machine";
/// Field manager for server-side apply.
pub const MANAGER: &str = "multica-fleet-controller";

pub struct AccountObjects {
    pub namespace: Namespace,
    pub service_account: ServiceAccount,
    pub network_policies: Vec<NetworkPolicy>,
    pub quota: ResourceQuota,
    /// `None` while the source Secret is missing.
    pub key_secret: Option<Secret>,
}

fn labels(account: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ACCOUNT_LABEL.to_string(), account.to_string()),
        (
            "app.kubernetes.io/managed-by".to_string(),
            MANAGER.to_string(),
        ),
    ])
}

fn owner_ref(account: &Account) -> Option<OwnerReference> {
    account.controller_owner_ref(&())
}

fn meta(account: &Account, name: &str) -> ObjectMeta {
    let acc = account.metadata.name.clone().unwrap_or_default();
    ObjectMeta {
        name: Some(name.to_string()),
        namespace: Some(account_namespace(&acc)),
        labels: Some(labels(&acc)),
        owner_references: owner_ref(account).map(|o| vec![o]),
        ..Default::default()
    }
}

/// Builds everything an account needs. `token` is the personal access key from the source Secret.
pub fn desired(account: &Account, token: Option<&[u8]>, cfg: &Config) -> AccountObjects {
    let acc = account.metadata.name.clone().unwrap_or_default();
    let ns = account_namespace(&acc);

    // The namespace is deliberately not owned by the Account: deleting it is the finalizer's job
    // (drain machines, delete runtimes), never the garbage collector's.
    let mut ns_labels = labels(&acc);
    // Machines run privileged inside their Kata VM; nobody but the controller creates pods here.
    ns_labels.insert(
        "pod-security.kubernetes.io/enforce".into(),
        "privileged".into(),
    );
    let namespace = Namespace {
        metadata: ObjectMeta {
            name: Some(ns.clone()),
            labels: Some(ns_labels),
            ..Default::default()
        },
        ..Default::default()
    };

    let service_account = ServiceAccount {
        metadata: meta(account, MACHINE_SERVICE_ACCOUNT),
        automount_service_account_token: Some(false),
        ..Default::default()
    };

    let max_machines = account
        .spec
        .limits
        .as_ref()
        .and_then(|l| l.max_machines)
        .unwrap_or(cfg.default_max_machines_per_user);
    let quota = ResourceQuota {
        metadata: meta(account, "fleet"),
        spec: Some(ResourceQuotaSpec {
            hard: Some(BTreeMap::from([
                ("pods".to_string(), Quantity(max_machines.to_string())),
                // home, data, docker per machine
                (
                    "persistentvolumeclaims".to_string(),
                    Quantity((max_machines * 3).to_string()),
                ),
            ])),
            ..Default::default()
        }),
        ..Default::default()
    };

    let key_secret = token.map(|t| Secret {
        metadata: meta(account, KEY_SECRET),
        type_: Some("Opaque".into()),
        data: Some(BTreeMap::from([(
            "MULTICA_TOKEN".to_string(),
            ByteString(t.to_vec()),
        )])),
        ..Default::default()
    });

    AccountObjects {
        namespace,
        service_account,
        network_policies: network_policies(account),
        quota,
        key_secret,
    }
}

/// Default deny in the user namespace; ingress only from `fleet-system` (portal, controller →
/// fleet-agent); egress only DNS here. Machines get their egress presets per machine.
fn network_policies(account: &Account) -> Vec<NetworkPolicy> {
    let all_pods = LabelSelector::default();
    let system = NetworkPolicyPeer {
        namespace_selector: Some(LabelSelector {
            match_labels: Some(BTreeMap::from([(
                "kubernetes.io/metadata.name".to_string(),
                SYSTEM_NAMESPACE.to_string(),
            )])),
            ..Default::default()
        }),
        ..Default::default()
    };
    let dns_port = |protocol: &str| NetworkPolicyPort {
        port: Some(IntOrString::Int(53)),
        protocol: Some(protocol.into()),
        ..Default::default()
    };
    vec![
        NetworkPolicy {
            metadata: meta(account, "default-deny"),
            spec: Some(NetworkPolicySpec {
                pod_selector: Some(all_pods.clone()),
                policy_types: Some(vec!["Ingress".into(), "Egress".into()]),
                ..Default::default()
            }),
        },
        NetworkPolicy {
            metadata: meta(account, "allow-fleet-system"),
            spec: Some(NetworkPolicySpec {
                pod_selector: Some(all_pods.clone()),
                policy_types: Some(vec!["Ingress".into()]),
                ingress: Some(vec![NetworkPolicyIngressRule {
                    from: Some(vec![system]),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
        },
        NetworkPolicy {
            metadata: meta(account, "allow-dns"),
            spec: Some(NetworkPolicySpec {
                pod_selector: Some(all_pods),
                policy_types: Some(vec!["Egress".into()]),
                egress: Some(vec![NetworkPolicyEgressRule {
                    ports: Some(vec![dns_port("UDP"), dns_port("TCP")]),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(max: Option<u32>) -> Account {
        let mut a: Account = serde_yaml::from_str(&format!(
            r#"
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: Account
metadata: {{name: alice, uid: "11111111-2222-3333-4444-555555555555"}}
spec:
  owner: {{issuer: "https://id", subject: "s"}}
  multica: {{userID: "u1", keySecretRef: {{namespace: fleet-system, name: account-alice-key}}}}
  limits: {{maxMachines: {}}}
"#,
            max.map(|m| m.to_string()).unwrap_or("null".into())
        ))
        .unwrap();
        a.metadata.resource_version = None;
        a
    }

    fn cfg() -> Config {
        Config::from_vars([("FLEET_MULTICA_SERVER_URL", "http://m")]).unwrap()
    }

    #[test]
    fn namespace_is_labelled_and_not_owned() {
        let o = desired(&account(None), None, &cfg());
        let md = &o.namespace.metadata;
        assert_eq!(md.name.as_deref(), Some("fleet-alice"));
        let l = md.labels.as_ref().unwrap();
        assert_eq!(l[ACCOUNT_LABEL], "alice");
        assert_eq!(l["pod-security.kubernetes.io/enforce"], "privileged");
        assert!(md.owner_references.is_none());
        assert!(o.key_secret.is_none());
    }

    #[test]
    fn owned_objects_point_to_the_account() {
        let o = desired(&account(None), Some(b"mul_x"), &cfg());
        let s = o.key_secret.unwrap();
        assert_eq!(s.metadata.namespace.as_deref(), Some("fleet-alice"));
        assert_eq!(s.data.unwrap()["MULTICA_TOKEN"].0, b"mul_x");
        let or = &s.metadata.owner_references.unwrap()[0];
        assert_eq!((or.kind.as_str(), or.name.as_str()), ("Account", "alice"));
        assert_eq!(or.controller, Some(true));
        assert_eq!(
            o.service_account.automount_service_account_token,
            Some(false)
        );
    }

    #[test]
    fn quota_follows_limits() {
        let hard = |o: AccountObjects| o.quota.spec.unwrap().hard.unwrap();
        let h = hard(desired(&account(None), None, &cfg()));
        assert_eq!(h["pods"].0, "3");
        assert_eq!(h["persistentvolumeclaims"].0, "9");
        let h = hard(desired(&account(Some(5)), None, &cfg()));
        assert_eq!(h["pods"].0, "5");
    }

    #[test]
    fn network_policies_default_deny() {
        let o = desired(&account(None), None, &cfg());
        let names: Vec<_> = o
            .network_policies
            .iter()
            .map(|p| p.metadata.name.clone().unwrap())
            .collect();
        assert_eq!(names, ["default-deny", "allow-fleet-system", "allow-dns"]);
        let deny = o.network_policies[0].spec.as_ref().unwrap();
        assert!(deny.ingress.is_none() && deny.egress.is_none());
    }
}
