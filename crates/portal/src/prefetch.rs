//! Machine image prefetch (Admin page, HOME-25): pulls the machine images onto every node ahead of
//! time, so the next machine start or update does not wait for a multi-GB pull.
//!
//! "Prefetch images" applies the DaemonSet `machine-image-prefetch` in `fleet-system`: one init
//! container per machine image (every `MachineProfile` image and `FLEET_MACHINE_IMAGE`) with
//! `imagePullPolicy: Always` that only runs `true`, then a tiny `sleep` container (the first image,
//! nothing else to pull) that keeps the pod — and with it the images — on the node, so the kubelet's
//! image GC keeps them. A new click changes a pod-template annotation: the pods are replaced and pull
//! the current digest of moving tags (e.g. `:main`) again. "Remove" deletes the DaemonSet.
//!
//! Kata: the image is pulled by the node's containerd, which Kata's runtime classes share (unless a
//! confidential guest-pull setup is used, where nothing can be prefetched on the host).

use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{
    DaemonSet, DaemonSetSpec, DaemonSetUpdateStrategy, RollingUpdateDaemonSet,
};
use k8s_openapi::api::core::v1::{
    Capabilities, Container, PodSecurityContext, PodSpec, PodTemplateSpec, ResourceRequirements,
    SecurityContext, Toleration,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Api;
use kube::api::{DeleteParams, ObjectMeta, Patch, PatchParams};

use api::SYSTEM_NAMESPACE;

pub const NAME: &str = "machine-image-prefetch";
const STAMP: &str = "fleet.niki-on-github.github.io/prefetch-at";

/// The DaemonSet for these images (deduplicated, in order); `stamp` forces new pods.
pub fn daemonset(images: &[String], stamp: &str) -> DaemonSet {
    let mut seen = vec![];
    for i in images {
        if !i.trim().is_empty() && !seen.contains(i) {
            seen.push(i.clone());
        }
    }
    let labels = BTreeMap::from([
        ("app.kubernetes.io/name".to_string(), NAME.to_string()),
        (
            "app.kubernetes.io/managed-by".to_string(),
            crate::account::MANAGER.to_string(),
        ),
    ]);
    let tiny = ResourceRequirements {
        requests: Some(BTreeMap::from([
            ("cpu".into(), Quantity("1m".into())),
            ("memory".into(), Quantity("8Mi".into())),
        ])),
        limits: Some(BTreeMap::from([("memory".into(), Quantity("64Mi".into()))])),
        ..Default::default()
    };
    let locked = SecurityContext {
        allow_privilege_escalation: Some(false),
        read_only_root_filesystem: Some(true),
        capabilities: Some(Capabilities {
            drop: Some(vec!["ALL".into()]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let container = |name: String, image: &str, command: Vec<&str>, policy: &str| Container {
        name,
        image: Some(image.to_string()),
        image_pull_policy: Some(policy.into()),
        command: Some(command.into_iter().map(String::from).collect()),
        resources: Some(tiny.clone()),
        security_context: Some(locked.clone()),
        ..Default::default()
    };
    let init = seen
        .iter()
        .enumerate()
        .map(|(n, i)| container(format!("pull-{n}"), i, vec!["true"], "Always"))
        .collect();
    let hold = seen.first().map(String::as_str).unwrap_or("busybox");
    DaemonSet {
        metadata: ObjectMeta {
            name: Some(NAME.into()),
            namespace: Some(SYSTEM_NAMESPACE.into()),
            labels: Some(labels.clone()),
            ..Default::default()
        },
        spec: Some(DaemonSetSpec {
            selector: LabelSelector {
                match_labels: Some(labels.clone()),
                ..Default::default()
            },
            update_strategy: Some(DaemonSetUpdateStrategy {
                type_: Some("RollingUpdate".into()),
                rolling_update: Some(RollingUpdateDaemonSet {
                    max_unavailable: Some(IntOrString::String("100%".into())),
                    ..Default::default()
                }),
            }),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(labels),
                    annotations: Some(BTreeMap::from([(STAMP.into(), stamp.into())])),
                    ..Default::default()
                }),
                spec: Some(PodSpec {
                    init_containers: Some(init),
                    containers: vec![container(
                        "hold".into(),
                        hold,
                        vec!["sleep", "infinity"],
                        "IfNotPresent",
                    )],
                    automount_service_account_token: Some(false),
                    enable_service_links: Some(false),
                    termination_grace_period_seconds: Some(1),
                    priority_class_name: None,
                    security_context: Some(PodSecurityContext {
                        run_as_non_root: Some(true),
                        run_as_user: Some(65534),
                        run_as_group: Some(65534),
                        ..Default::default()
                    }),
                    node_selector: Some(BTreeMap::from([(
                        "kubernetes.io/os".into(),
                        "linux".into(),
                    )])),
                    // every node a machine may land on, tainted or not
                    tolerations: Some(vec![Toleration {
                        operator: Some("Exists".into()),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
            },
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// What the Admin page shows about the prefetch.
pub struct Status {
    pub images: Vec<String>,
    /// `None`: not running.
    pub nodes: Option<(i32, i32)>,
    pub started: String,
}

impl Status {
    pub fn done(&self) -> bool {
        matches!(self.nodes, Some((want, ready)) if want > 0 && ready >= want)
    }
}

fn api(kube: &kube::Client) -> Api<DaemonSet> {
    Api::namespaced(kube.clone(), SYSTEM_NAMESPACE)
}

/// Current state (a missing DaemonSet or an API error = not running).
pub async fn status(kube: &kube::Client, images: Vec<String>) -> Status {
    let ds = api(kube).get_opt(NAME).await.ok().flatten();
    let nodes = ds.as_ref().and_then(|d| d.status.as_ref()).map(|s| {
        // pods of an older template do not count: they hold the previous pull
        (
            s.desired_number_scheduled,
            s.updated_number_scheduled.unwrap_or(0).min(s.number_ready),
        )
    });
    let started = ds
        .as_ref()
        .and_then(|d| d.spec.as_ref())
        .and_then(|s| s.template.metadata.as_ref())
        .and_then(|m| m.annotations.as_ref())
        .and_then(|a| a.get(STAMP).cloned())
        .unwrap_or_default();
    Status {
        images,
        nodes: ds.map(|_| nodes.unwrap_or((0, 0))),
        started,
    }
}

pub async fn start(kube: &kube::Client, images: &[String], stamp: &str) -> Result<(), kube::Error> {
    api(kube)
        .patch(
            NAME,
            &PatchParams::apply(crate::account::MANAGER).force(),
            &Patch::Apply(&daemonset(images, stamp)),
        )
        .await
        .map(|_| ())
}

pub async fn stop(kube: &kube::Client) -> Result<(), kube::Error> {
    match api(kube).delete(NAME, &DeleteParams::background()).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(e)) if e.code == 404 => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pull_per_image_and_a_tiny_holder() {
        let ds = daemonset(
            &["a:1".into(), "b:main".into(), "a:1".into(), " ".into()],
            "t1",
        );
        let pod = ds.spec.as_ref().unwrap().template.spec.as_ref().unwrap();
        let init = pod.init_containers.as_ref().unwrap();
        assert_eq!(init.len(), 2);
        assert_eq!(init[1].image.as_deref(), Some("b:main"));
        assert_eq!(init[1].image_pull_policy.as_deref(), Some("Always"));
        assert_eq!(init[0].command.as_ref().unwrap(), &["true"]);
        assert_eq!(pod.containers[0].image.as_deref(), Some("a:1"));
        assert_eq!(
            pod.containers[0].image_pull_policy.as_deref(),
            Some("IfNotPresent")
        );
        assert_eq!(
            pod.tolerations.as_ref().unwrap()[0].operator.as_deref(),
            Some("Exists")
        );
        assert_eq!(pod.automount_service_account_token, Some(false));
        let ann = ds
            .spec
            .as_ref()
            .unwrap()
            .template
            .metadata
            .as_ref()
            .unwrap()
            .annotations
            .as_ref()
            .unwrap();
        assert_eq!(ann[STAMP], "t1");
        assert_eq!(ds.metadata.namespace.as_deref(), Some("fleet-system"));
    }
}
