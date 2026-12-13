//! Desired objects of a `Machine` (plan: Machine pod L345–358, Storage L537–566, Retention L594–610).
//! Pure functions; the reconcile loop decides *when* a changed StatefulSet may be applied.

use std::collections::BTreeMap;

use api::config::{ReclaimPolicy, go_duration};
use api::{ACCOUNT_LABEL, Account, Config, MACHINE_LABEL, Machine, MachineProfileSpec};
use k8s_openapi::ByteString;
use k8s_openapi::api::apps::v1::{StatefulSet, StatefulSetSpec};
use k8s_openapi::api::core::v1::{
    ConfigMapVolumeSource, Container, EmptyDirVolumeSource, EnvFromSource, EnvVar,
    PersistentVolumeClaim, PersistentVolumeClaimSpec, PersistentVolumeClaimVolumeSource,
    PodSecurityContext, PodSpec, PodTemplateSpec, ResourceRequirements, Secret, SecretEnvSource,
    SecretVolumeSource, SecurityContext, Service, ServicePort, ServiceSpec, Toleration, Volume,
    VolumeDevice, VolumeMount, VolumeResourceRequirements,
};
use k8s_openapi::api::networking::v1::{NetworkPolicy, NetworkPolicyEgressRule, NetworkPolicySpec};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use kube::{Resource, ResourceExt};

use crate::account::{KEY_SECRET, MACHINE_SERVICE_ACCOUNT, MANAGER};

/// Port of the daemon's local health server (`GET /health`, `POST /shutdown`).
pub const DAEMON_PORT: i32 = 19514;
/// Port of `fleet-agent` in the machine pod.
pub const FLEET_AGENT_PORT: i32 = 8443;
/// The daemon's device name (`MULTICA_DAEMON_DEVICE_NAME`); Multica stores it as the runtimes'
/// `device_info`, so the finalizer can find a machine's runtimes without its recorded status.
pub fn device_name(account: &str, machine: &str) -> String {
    format!("{account}-{machine}")
}

/// Block device the entrypoint formats and mounts for Docker data.
pub const DOCKER_DEVICE: &str = "/dev/docker-disk";
/// Annotation on the pod template with the hash of all inputs (detects pending changes).
pub const HASH_ANNOTATION: &str = "fleet.niki-on-github.github.io/applied-hash";
pub use api::machine::{RELEASED_ANNOTATION, RELEASED_LABEL, VOLUMES, machine_of_pvc};

/// Variable read by `agent-sandbox`: variables that look secret but are passed into the task sandbox.
pub const SANDBOX_PASS_ENV: &str = "AGENT_SANDBOX_PASS_ENV";

/// Directory of the fleet-agent token (`token`) in the machine; see `fleet.sh`.
pub const FLEET_AGENT_TOKEN_DIR: &str = "/etc/fleet-agent";

/// Secret with the machine's fleet-agent token (key `token`), in the machine's namespace.
pub fn agent_secret_name(machine: &str) -> String {
    format!("{machine}-fleet-agent")
}

/// The token Secret; created once, never rotated by apply (the token is random).
pub fn agent_token_secret(machine: &Machine, token: &str) -> Secret {
    let name = machine.name_any();
    Secret {
        metadata: ObjectMeta {
            name: Some(agent_secret_name(&name)),
            namespace: machine.namespace(),
            labels: Some(BTreeMap::from([(MACHINE_LABEL.to_string(), name.clone())])),
            owner_references: machine.controller_owner_ref(&()).map(|o| vec![o]),
            ..Default::default()
        },
        type_: Some("Opaque".into()),
        data: Some(BTreeMap::from([(
            "token".to_string(),
            ByteString(token.as_bytes().to_vec()),
        )])),
        ..Default::default()
    }
}

pub struct MachineObjects {
    pub statefulset: StatefulSet,
    pub service: Service,
    /// Volumes `<machine>-home`, `<machine>-data` (+ `<machine>-docker`), owned by the controller and
    /// not by the StatefulSet, so their size can grow later (volumeClaimTemplates are immutable).
    pub pvcs: Vec<PersistentVolumeClaim>,
    /// Hash of the pod template; differs from the running one → restart needed.
    pub hash: String,
    /// `<machine>-egress`: the account namespace denies everything but DNS, so the machine needs its
    /// own allow rule (see [`desired`]). Applied every round, like the Service; restarts nothing.
    pub egress: NetworkPolicy,
}

/// Checks a profile before machines use it.
pub fn validate_profile(profile: &MachineProfileSpec, cfg: &Config) -> Result<(), String> {
    api::profile::validate(profile, cfg)
}

fn runtime_class(profile: &MachineProfileSpec, cfg: &Config) -> String {
    api::profile::runtime_class(profile, cfg)
}

fn env(name: &str, value: impl Into<String>) -> EnvVar {
    EnvVar {
        name: name.into(),
        value: Some(value.into()),
        ..Default::default()
    }
}

/// Name of a machine volume (`home`, `data`, `docker`).
pub fn pvc_name(machine: &str, volume: &str) -> String {
    format!("{machine}-{volume}")
}

/// Name of the machine's egress policy.
pub fn egress_name(machine: &str) -> String {
    format!("{machine}-egress")
}

fn q(s: &str) -> Quantity {
    Quantity(s.to_string())
}

/// Builds the StatefulSet and headless Service of a machine.
pub fn desired(
    machine: &Machine,
    profile: &MachineProfileSpec,
    account: &Account,
    cfg: &Config,
) -> MachineObjects {
    let name = machine.name_any();
    let ns = machine.namespace().unwrap_or_default();
    let acc = account.name_any();
    let spec = &machine.spec;

    let labels = BTreeMap::from([
        (ACCOUNT_LABEL.to_string(), acc.clone()),
        (MACHINE_LABEL.to_string(), name.clone()),
    ]);
    let mut obj_labels = labels.clone();
    obj_labels.insert("app.kubernetes.io/managed-by".into(), MANAGER.into());
    let meta = ObjectMeta {
        name: Some(name.clone()),
        namespace: Some(ns.clone()),
        labels: Some(obj_labels),
        owner_references: machine.controller_owner_ref(&()).map(|o| vec![o]),
        ..Default::default()
    };

    // ---- environment
    let retention = account
        .spec
        .retention
        .as_ref()
        .and_then(|r| r.task_dirs.clone())
        .unwrap_or_default();
    let gc =
        |user: &Option<String>, default| go_duration(cfg.clamp_retention(user.as_deref(), default));
    let mut envs = vec![
        env(
            "DIND_MODE",
            if profile.docker.enabled {
                "rootful"
            } else {
                "off"
            },
        ),
        env("AGENT_SANDBOX", profile.sandbox.as_env()),
        env("MULTICA_SERVER_URL", &cfg.multica_server_url),
        env("MULTICA_DAEMON_DEVICE_NAME", device_name(&acc, &name)),
        env("MULTICA_AGENT_RUNTIME_NAME", &spec.display_name),
        env(
            "MULTICA_DAEMON_MAX_CONCURRENT_TASKS",
            spec.max_concurrent_tasks
                .unwrap_or(cfg.default_max_concurrent_tasks)
                .to_string(),
        ),
        env("MULTICA_DAEMON_PORT", DAEMON_PORT.to_string()),
        // fleet-agent terminal (P2c): login allow-list and idle timeout
        env("FLEET_LOGIN_COMMANDS", cfg.login_commands.join(",")),
        env(
            "FLEET_SHELL_IDLE_TIMEOUT_SECONDS",
            cfg.shell_idle_timeout.as_secs().to_string(),
        ),
        env(
            "MULTICA_GC_COMPLETED_TASK_TTL",
            gc(&retention.completed, cfg.retention_task_dirs_completed),
        ),
        env(
            "MULTICA_GC_ARTIFACT_TTL",
            gc(&retention.artifacts, cfg.retention_task_dirs_artifacts),
        ),
        env(
            "MULTICA_GC_IDLE_CHAT_CHECKOUT_TTL",
            gc(&retention.idle_chat, cfg.retention_task_dirs_idle_chat),
        ),
    ];
    if let Some(app) = &cfg.multica_app_url {
        envs.push(env("MULTICA_APP_URL", app));
    }
    if !spec.clis.is_empty() {
        // read by the machine image's entrypoint (P2): only these CLIs are offered to the daemon
        envs.push(env("FLEET_MACHINE_CLIS", spec.clis.join(",")));
    }
    if profile.docker.enabled {
        envs.push(env("FLEET_DOCKER_DEVICE", DOCKER_DEVICE));
    }
    for (k, v) in &profile.env {
        if !envs.iter().any(|e| &e.name == k) {
            envs.push(env(k, v));
        }
    }

    let secret_env = |n: &str| EnvFromSource {
        secret_ref: Some(SecretEnvSource {
            name: n.into(),
            optional: Some(false),
        }),
        ..Default::default()
    };
    let mut env_from = vec![secret_env(KEY_SECRET)];
    env_from.extend(spec.env_from.iter().map(|e| secret_env(&e.secret_ref.name)));

    // ---- resources
    let r = spec.resources.clone().unwrap_or_default();
    let pick = |v: &Option<String>, d: &String| q(v.as_deref().unwrap_or(d));
    let resources = ResourceRequirements {
        requests: Some(BTreeMap::from([
            (
                "cpu".into(),
                pick(&r.cpu_request, &cfg.default_machine_cpu_request),
            ),
            (
                "memory".into(),
                pick(&r.memory_request, &cfg.default_machine_memory_request),
            ),
        ])),
        limits: Some(BTreeMap::from([
            (
                "cpu".into(),
                pick(&r.cpu_limit, &cfg.default_machine_cpu_limit),
            ),
            (
                "memory".into(),
                pick(&r.memory_limit, &cfg.default_machine_memory_limit),
            ),
        ])),
        ..Default::default()
    };

    // ---- volumes
    let mount = |n: &str, p: &str| VolumeMount {
        name: n.into(),
        mount_path: p.into(),
        ..Default::default()
    };
    let mut mounts = vec![
        mount("home", "/home/agent"),
        mount("data", "/data"),
        mount("shm", "/dev/shm"),
        mount("tmp", "/tmp"),
        VolumeMount {
            name: "fleet-agent".into(),
            mount_path: FLEET_AGENT_TOKEN_DIR.into(),
            read_only: Some(true),
            ..Default::default()
        },
    ];
    let mut volumes = vec![
        Volume {
            name: "shm".into(),
            empty_dir: Some(EmptyDirVolumeSource {
                medium: Some("Memory".into()),
                size_limit: Some(q("2Gi")),
            }),
            ..Default::default()
        },
        Volume {
            name: "tmp".into(),
            empty_dir: Some(Default::default()),
            ..Default::default()
        },
        Volume {
            name: "fleet-agent".into(),
            secret: Some(SecretVolumeSource {
                secret_name: Some(agent_secret_name(&name)),
                default_mode: Some(0o440), // agent user via fsGroup 1000
                ..Default::default()
            }),
            ..Default::default()
        },
    ];
    for (i, f) in profile.files.iter().enumerate() {
        let vol = format!("file-{i}");
        let key = f
            .key
            .clone()
            .unwrap_or_else(|| f.path.rsplit('/').next().unwrap_or(&f.path).to_string());
        volumes.push(Volume {
            name: vol.clone(),
            config_map: Some(ConfigMapVolumeSource {
                name: f.config_map_ref.name.clone(),
                ..Default::default()
            }),
            ..Default::default()
        });
        mounts.push(VolumeMount {
            name: vol,
            mount_path: f.path.clone(),
            sub_path: Some(key),
            read_only: Some(true),
            ..Default::default()
        });
    }

    // env profiles (portal, copied from fleet-system); optional, updates reach the pod without a restart
    volumes.push(Volume {
        name: "env-profiles".into(),
        secret: Some(SecretVolumeSource {
            secret_name: Some(api::ENV_PROFILES_SECRET.into()),
            optional: Some(true),
            default_mode: Some(0o440),
            ..Default::default()
        }),
        ..Default::default()
    });
    mounts.push(VolumeMount {
        name: "env-profiles".into(),
        mount_path: "/etc/multica-agent-runtime/profiles".into(),
        read_only: Some(true),
        ..Default::default()
    });

    let storage = spec.storage.clone().unwrap_or_default();
    // Retain: the PVCs outlive the Machine. Delete: garbage-collected with the Machine (after the
    // finalizer has stopped the pod).
    let pvc_owner = match cfg.storage_reclaim_policy {
        ReclaimPolicy::Retain => None,
        ReclaimPolicy::Delete => meta.owner_references.clone(),
    };
    let pvc = |n: &str, size: &str, class: &Option<String>, block: bool| PersistentVolumeClaim {
        metadata: ObjectMeta {
            name: Some(pvc_name(&name, n)),
            namespace: Some(ns.clone()),
            labels: meta.labels.clone(),
            owner_references: pvc_owner.clone(),
            ..Default::default()
        },
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".into()]),
            storage_class_name: class.clone(),
            volume_mode: block.then(|| "Block".into()),
            resources: Some(VolumeResourceRequirements {
                requests: Some(BTreeMap::from([("storage".into(), q(size))])),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut claims = vec![
        pvc(
            "home",
            storage.home.as_deref().unwrap_or(&cfg.storage_home_size),
            &cfg.storage_class,
            false,
        ),
        pvc(
            "data",
            storage.data.as_deref().unwrap_or(&cfg.storage_data_size),
            &cfg.storage_class,
            false,
        ),
    ];
    let mut devices = None;
    if profile.docker.enabled {
        claims.push(pvc(
            "docker",
            storage
                .docker
                .as_deref()
                .unwrap_or(&cfg.storage_docker_size),
            &cfg.docker_storage_class,
            true,
        ));
        devices = Some(vec![VolumeDevice {
            name: "docker".into(),
            device_path: DOCKER_DEVICE.into(),
        }]);
    }
    for (vol, c) in ["home", "data", "docker"].into_iter().zip(&claims) {
        let claim = c.metadata.name.clone().unwrap_or_default();
        volumes.push(Volume {
            name: vol.into(),
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: claim,
                read_only: None,
            }),
            ..Default::default()
        });
    }

    let container = Container {
        name: "machine".into(),
        image: Some(profile.image.clone()),
        args: Some(vec!["daemon".into()]),
        env: Some(envs),
        env_from: Some(env_from),
        resources: Some(resources),
        security_context: Some(SecurityContext {
            // privileged inside the Kata VM only (privileged_without_host_devices = true)
            privileged: Some(profile.docker.enabled),
            run_as_user: Some(0),
            ..Default::default()
        }),
        volume_mounts: Some(mounts),
        volume_devices: devices,
        ports: Some(vec![k8s_openapi::api::core::v1::ContainerPort {
            name: Some("fleet-agent".into()),
            container_port: FLEET_AGENT_PORT,
            ..Default::default()
        }]),
        ..Default::default()
    };

    let pod_spec = PodSpec {
        runtime_class_name: Some(runtime_class(profile, cfg)),
        service_account_name: Some(MACHINE_SERVICE_ACCOUNT.into()),
        automount_service_account_token: Some(false),
        enable_service_links: Some(false),
        termination_grace_period_seconds: Some(cfg.machine_drain_timeout.as_secs() as i64),
        security_context: Some(PodSecurityContext {
            fs_group: Some(1000),
            fs_group_change_policy: Some("OnRootMismatch".into()),
            ..Default::default()
        }),
        node_selector: (!profile.node_selector.is_empty()).then(|| profile.node_selector.clone()),
        tolerations: (!profile.tolerations.is_empty()).then(|| {
            profile
                .tolerations
                .iter()
                .map(|t| Toleration {
                    key: t.key.clone(),
                    operator: t.operator.clone(),
                    value: t.value.clone(),
                    effect: t.effect.clone(),
                    toleration_seconds: t.toleration_seconds,
                })
                .collect()
        }),
        containers: vec![container],
        volumes: Some(volumes),
        ..Default::default()
    };

    let mut template = PodTemplateSpec {
        metadata: Some(ObjectMeta {
            labels: Some(labels.clone()),
            ..Default::default()
        }),
        spec: Some(pod_spec),
    };
    let hash = fnv_hash(&serde_json::to_string(&template).expect("pod template serializes"));
    template.metadata.as_mut().unwrap().annotations = Some(BTreeMap::from([(
        HASH_ANNOTATION.to_string(),
        hash.clone(),
    )]));

    // ---- egress
    // `Account` installs default-deny (Ingress+Egress) plus DNS in the user namespace; a machine
    // alone would never reach the Multica server, registries or the internet. Give it an explicit
    // allow-all egress policy: the account's default-deny ingress still keeps other accounts out,
    // and per-profile egress presets (`MachineProfile.spec.egress`) narrow this later (P4).
    let egress = NetworkPolicy {
        metadata: ObjectMeta {
            name: Some(egress_name(&name)),
            namespace: Some(ns.clone()),
            labels: meta.labels.clone(),
            owner_references: machine.controller_owner_ref(&()).map(|o| vec![o]),
            ..Default::default()
        },
        spec: Some(NetworkPolicySpec {
            pod_selector: Some(LabelSelector {
                match_labels: Some(labels.clone()),
                ..Default::default()
            }),
            policy_types: Some(vec!["Egress".into()]),
            // A rule without `to`/`ports` allows all egress.
            egress: Some(vec![NetworkPolicyEgressRule::default()]),
            ..Default::default()
        }),
    };

    let statefulset = StatefulSet {
        metadata: meta.clone(),
        spec: Some(StatefulSetSpec {
            replicas: Some(if spec.paused { 0 } else { 1 }),
            service_name: Some(name.clone()),
            selector: LabelSelector {
                match_labels: Some(labels.clone()),
                ..Default::default()
            },
            template,
            ..Default::default()
        }),
        ..Default::default()
    };

    let service = Service {
        metadata: meta,
        spec: Some(ServiceSpec {
            cluster_ip: Some("None".into()),
            selector: Some(labels),
            ports: Some(vec![ServicePort {
                name: Some("fleet-agent".into()),
                port: FLEET_AGENT_PORT,
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    };

    MachineObjects {
        statefulset,
        service,
        egress,
        pvcs: claims,
        hash,
    }
}

/// Adds the names of the variables of the machine's attached token sets to
/// `AGENT_SANDBOX_PASS_ENV`, so they reach the task sandbox: `agent-sandbox` drops every variable
/// whose name looks secret unless it is listed there (cluster test R2). The values stay in the
/// Secrets; the controller reads them from the copied token Secrets only to learn their keys.
/// The pod-template hash is recomputed, so attaching a token set restarts the machine per the
/// update policy.
pub fn set_sandbox_pass_env(objs: &mut MachineObjects, keys: &[String]) {
    let mut names: Vec<String> = keys
        .iter()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty() && !k.starts_with("MULTICA_"))
        .map(String::from)
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return;
    }
    let Some(sts) = objs.statefulset.spec.as_mut() else {
        return;
    };
    let Some(spec) = sts.template.spec.as_mut() else {
        return;
    };
    let Some(container) = spec.containers.first_mut() else {
        return;
    };
    let envs = container.env.get_or_insert_with(Vec::new);
    // a profile may already list names (comma or space separated): keep them
    let existing: Vec<String> = envs
        .iter()
        .find(|e| e.name == SANDBOX_PASS_ENV)
        .and_then(|e| e.value.clone())
        .unwrap_or_default()
        .split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    names.extend(existing);
    names.sort();
    names.dedup();
    let value = names.join(",");
    match envs.iter_mut().find(|e| e.name == SANDBOX_PASS_ENV) {
        Some(e) => e.value = Some(value),
        None => envs.push(env(SANDBOX_PASS_ENV, value)),
    }
    objs.hash = recompute_hash(&mut sts.template);
}

/// Hash of a pod template without its own [`HASH_ANNOTATION`] (same input as [`desired`]).
fn recompute_hash(template: &mut PodTemplateSpec) -> String {
    let mut bare = template.clone();
    if let Some(meta) = bare.metadata.as_mut() {
        meta.annotations = None;
    }
    let hash = fnv_hash(&serde_json::to_string(&bare).expect("pod template serializes"));
    template
        .metadata
        .get_or_insert_with(Default::default)
        .annotations
        .get_or_insert_with(BTreeMap::new)
        .insert(HASH_ANNOTATION.to_string(), hash.clone());
    hash
}

/// FNV-1a 64: stable across Rust versions (unlike `DefaultHasher`).
fn fnv_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pvc_machine_name() {
        assert_eq!(machine_of_pvc("web-home"), Some("web"));
        assert_eq!(machine_of_pvc("web-docker"), Some("web"));
        assert_eq!(machine_of_pvc("web-shm"), None);
        assert_eq!(machine_of_pvc("web"), None);
    }

    fn account(retention: &str) -> Account {
        serde_yaml::from_str(&format!(
            r#"
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: Account
metadata: {{name: alice, uid: "a"}}
spec:
  owner: {{issuer: "https://id", subject: "s"}}
  multica: {{userID: "u1", keySecretRef: {{namespace: fleet-system, name: k}}}}
  retention: {retention}
"#
        ))
        .unwrap()
    }

    fn machine(extra: &str) -> Machine {
        serde_yaml::from_str(&format!(
            r#"
apiVersion: fleet.niki-on-github.github.io/v1alpha1
kind: Machine
metadata: {{name: web, namespace: fleet-alice, uid: "m"}}
spec:
  displayName: "alice · web"
  envFrom: [{{secretRef: {{name: tokens}}}}]
  {extra}
"#
        ))
        .unwrap()
    }

    fn profile(yaml: &str) -> MachineProfileSpec {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn cfg() -> Config {
        Config::from_vars([
            ("FLEET_MULTICA_SERVER_URL", "http://multica:8080"),
            ("FLEET_DOCKER_STORAGE_CLASS", "zvol"),
            ("FLEET_MACHINE_IMAGES", "img:1"),
        ])
        .unwrap()
    }

    fn container(o: &MachineObjects) -> &Container {
        &o.statefulset
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap()
            .containers[0]
    }

    fn env_of<'a>(o: &'a MachineObjects, name: &str) -> Option<&'a str> {
        container(o)
            .env
            .as_ref()
            .unwrap()
            .iter()
            .find(|e| e.name == name)?
            .value
            .as_deref()
    }

    #[test]
    fn statefulset_with_defaults() {
        let o = desired(
            &machine(""),
            &profile("image: img:1"),
            &account("{}"),
            &cfg(),
        );
        let sts = o.statefulset.spec.as_ref().unwrap();
        assert_eq!(sts.replicas, Some(1));
        assert_eq!(sts.service_name.as_deref(), Some("web"));
        let pod = sts.template.spec.as_ref().unwrap();
        assert_eq!(pod.runtime_class_name.as_deref(), Some("kata-qemu"));
        assert_eq!(pod.termination_grace_period_seconds, Some(7200));
        assert_eq!(pod.automount_service_account_token, Some(false));
        let c = container(&o);
        assert_eq!(c.security_context.as_ref().unwrap().privileged, Some(true));
        assert_eq!(
            c.resources.as_ref().unwrap().limits.as_ref().unwrap()["memory"].0,
            "16Gi"
        );
        let from: Vec<_> = c
            .env_from
            .as_ref()
            .unwrap()
            .iter()
            .map(|e| e.secret_ref.as_ref().unwrap().name.clone())
            .collect();
        assert_eq!(from, ["multica-key", "tokens"]);
        assert_eq!(env_of(&o, "DIND_MODE"), Some("rootful"));
        assert_eq!(
            env_of(&o, "MULTICA_AGENT_RUNTIME_NAME"),
            Some("alice · web")
        );
        assert_eq!(env_of(&o, "MULTICA_DAEMON_MAX_CONCURRENT_TASKS"), Some("4"));
        assert_eq!(env_of(&o, "MULTICA_GC_COMPLETED_TASK_TTL"), Some("336h"));

        let claims = &o.pvcs;
        let names: Vec<_> = claims
            .iter()
            .map(|c| c.metadata.name.clone().unwrap())
            .collect();
        assert_eq!(names, ["web-home", "web-data", "web-docker"]);
        assert!(sts.volume_claim_templates.is_none());
        // Retain (default): PVCs are not owned by the Machine
        assert!(claims[0].metadata.owner_references.is_none());
        let vols = sts
            .template
            .spec
            .as_ref()
            .unwrap()
            .volumes
            .as_ref()
            .unwrap();
        let data = vols.iter().find(|v| v.name == "data").unwrap();
        assert_eq!(
            data.persistent_volume_claim.as_ref().unwrap().claim_name,
            "web-data"
        );
        let docker = claims[2].spec.as_ref().unwrap();
        assert_eq!(docker.volume_mode.as_deref(), Some("Block"));
        assert_eq!(docker.storage_class_name.as_deref(), Some("zvol"));
        assert_eq!(
            c.volume_devices.as_ref().unwrap()[0].device_path,
            DOCKER_DEVICE
        );
        assert_eq!(
            o.statefulset.metadata.owner_references.as_ref().unwrap()[0].kind,
            "Machine"
        );
    }

    #[test]
    fn egress_allows_all_for_the_machine_pods() {
        // Account namespaces deny all egress but DNS; without this rule the daemon never reaches the
        // Multica server and the machine never comes online.
        let o = desired(
            &machine(""),
            &profile("image: img:1"),
            &account("{}"),
            &cfg(),
        );
        let np = &o.egress;
        assert_eq!(np.metadata.name.as_deref(), Some("web-egress"));
        assert_eq!(np.metadata.namespace.as_deref(), Some("fleet-alice"));
        assert_eq!(
            np.metadata.owner_references.as_ref().unwrap()[0].kind,
            "Machine"
        );
        let spec = np.spec.as_ref().unwrap();
        assert_eq!(
            spec.policy_types.as_deref(),
            Some(&["Egress".to_string()][..])
        );
        let selector = spec
            .pod_selector
            .as_ref()
            .unwrap()
            .match_labels
            .as_ref()
            .unwrap();
        assert_eq!(
            selector.get("fleet.niki-on-github.github.io/machine"),
            Some(&"web".to_string())
        );
        // A rule without `to`/`ports` allows every egress destination.
        let rules = spec.egress.as_ref().unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].to.is_none() && rules[0].ports.is_none());
    }

    #[test]
    fn reclaim_delete_makes_machine_own_pvcs() {
        let cfg = Config::from_vars([
            ("FLEET_MULTICA_SERVER_URL", "http://multica:8080"),
            ("FLEET_MACHINE_IMAGES", "img:1"),
            ("FLEET_STORAGE_RECLAIM_POLICY", "Delete"),
        ])
        .unwrap();
        let o = desired(&machine(""), &profile("image: img:1"), &account("{}"), &cfg);
        for p in &o.pvcs {
            assert_eq!(
                p.metadata.owner_references.as_ref().unwrap()[0].kind,
                "Machine"
            );
            assert_eq!(p.metadata.namespace.as_deref(), Some("fleet-alice"));
        }
    }

    #[test]
    fn paused_no_docker_and_overrides() {
        let m = machine(
            "paused: true\n  clis: [claude, pi]\n  maxConcurrentTasks: 2\n  resources: {memoryLimit: 32Gi}\n  storage: {data: 200Gi}",
        );
        let p = profile(
            "image: img:1\ndocker: {enabled: false}\nsandbox: off\nenv: {A: b, DIND_MODE: x}",
        );
        let o = desired(
            &m,
            &p,
            &account("{taskDirs: {completed: 90d, artifacts: 1h}}"),
            &cfg(),
        );
        let sts = o.statefulset.spec.as_ref().unwrap();
        assert_eq!(sts.replicas, Some(0));
        assert_eq!(o.pvcs.len(), 2);
        assert_eq!(
            o.pvcs[1]
                .spec
                .as_ref()
                .unwrap()
                .resources
                .as_ref()
                .unwrap()
                .requests
                .as_ref()
                .unwrap()["storage"]
                .0,
            "200Gi"
        );
        let c = container(&o);
        assert_eq!(c.security_context.as_ref().unwrap().privileged, Some(false));
        assert!(c.volume_devices.is_none());
        assert_eq!(
            c.resources.as_ref().unwrap().limits.as_ref().unwrap()["memory"].0,
            "32Gi"
        );
        assert_eq!(env_of(&o, "DIND_MODE"), Some("off")); // profile env cannot override
        assert_eq!(env_of(&o, "A"), Some("b"));
        assert_eq!(env_of(&o, "AGENT_SANDBOX"), Some("off"));
        assert_eq!(env_of(&o, "FLEET_MACHINE_CLIS"), Some("claude,pi"));
        assert_eq!(env_of(&o, "MULTICA_DAEMON_MAX_CONCURRENT_TASKS"), Some("2"));
        assert_eq!(env_of(&o, "MULTICA_GC_COMPLETED_TASK_TTL"), Some("720h")); // clamped to 30d
        assert_eq!(env_of(&o, "MULTICA_GC_ARTIFACT_TTL"), Some("1h"));
        assert_eq!(
            env_of(&o, "FLEET_LOGIN_COMMANDS"),
            Some("claude,codex,pi,omp,gh")
        );
        assert_eq!(env_of(&o, "FLEET_SHELL_IDLE_TIMEOUT_SECONDS"), Some("1800"));
    }

    #[test]
    fn hash_changes_with_inputs_but_not_with_pause() {
        let a = account("{}");
        let p = profile("image: img:1");
        let h1 = desired(&machine(""), &p, &a, &cfg()).hash;
        assert_eq!(h1, desired(&machine(""), &p, &a, &cfg()).hash);
        assert_eq!(h1, desired(&machine("paused: true"), &p, &a, &cfg()).hash);
        assert_ne!(
            h1,
            desired(&machine(""), &profile("image: img:2"), &a, &cfg()).hash
        );
        assert_ne!(
            h1,
            desired(&machine("maxConcurrentTasks: 8"), &p, &a, &cfg()).hash
        );
    }

    #[test]
    fn profile_files_are_mounted() {
        let p = profile(
            "image: img:1\nfiles: [{configMapRef: {name: pi-models}, path: /home/agent/.pi/agent/models.json}]",
        );
        let o = desired(&machine(""), &p, &account("{}"), &cfg());
        let m = container(&o)
            .volume_mounts
            .as_ref()
            .unwrap()
            .iter()
            .find(|m| m.name == "file-0")
            .unwrap();
        assert_eq!(m.sub_path.as_deref(), Some("models.json"));
        assert_eq!(m.mount_path, "/home/agent/.pi/agent/models.json");
    }

    #[test]
    fn fleet_agent_token() {
        let m = machine("");
        let o = desired(&m, &profile("image: img:1"), &account("{}"), &cfg());
        let pod = o
            .statefulset
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap();
        let vol = pod
            .volumes
            .as_ref()
            .unwrap()
            .iter()
            .find(|v| v.name == "fleet-agent")
            .unwrap();
        assert_eq!(
            vol.secret.as_ref().unwrap().secret_name.as_deref(),
            Some("web-fleet-agent")
        );
        let t = api::agent_token(b"key", "fleet-alice", "web");
        let s = agent_token_secret(&m, &t);
        assert_eq!(s.metadata.namespace.as_deref(), Some("fleet-alice"));
        assert_eq!(s.data.unwrap()["token"].0, t.as_bytes());
    }

    #[test]
    fn token_set_keys_reach_the_sandbox() {
        let mut o = desired(
            &machine(""),
            &profile("image: img:1"),
            &account("{}"),
            &cfg(),
        );
        let before = o.hash.clone();
        set_sandbox_pass_env(
            &mut o,
            &[
                "CLAUDE_CODE_OAUTH_TOKEN".into(),
                "GH_TOKEN".into(),
                "MULTICA_TOKEN".into(),
                "  ".into(),
            ],
        );
        let envs = o
            .statefulset
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap()
            .containers[0]
            .env
            .as_ref()
            .unwrap();
        let pass = envs
            .iter()
            .find(|e| e.name == SANDBOX_PASS_ENV)
            .and_then(|e| e.value.clone())
            .unwrap();
        assert_eq!(pass, "CLAUDE_CODE_OAUTH_TOKEN,GH_TOKEN");
        // the hash covers the new env var, so the machine restarts per the update policy
        assert_ne!(o.hash, before);
        let annotated = o
            .statefulset
            .spec
            .clone()
            .unwrap()
            .template
            .metadata
            .unwrap()
            .annotations;
        assert_eq!(annotated.unwrap()[HASH_ANNOTATION], o.hash);
        // applying it again is stable and keeps a value a profile may have set
        set_sandbox_pass_env(&mut o, &["GH_TOKEN".into()]);
        let again = o
            .statefulset
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap()
            .containers[0]
            .env
            .as_ref()
            .unwrap()
            .iter()
            .find(|e| e.name == SANDBOX_PASS_ENV)
            .and_then(|e| e.value.clone())
            .unwrap();
        assert_eq!(again, "CLAUDE_CODE_OAUTH_TOKEN,GH_TOKEN");
    }

    #[test]
    fn profile_validation() {
        let c = cfg();
        assert!(validate_profile(&profile("image: img:1"), &c).is_ok());
        // any image, node selector: profiles are admin-written
        assert!(validate_profile(&profile("image: other\nnodeSelector: {a: b}"), &c).is_ok());
        assert!(validate_profile(&profile("image: ' '"), &c).is_err());
        // Docker needs a Kata class
        assert!(validate_profile(&profile("image: img:1\nruntimeClassName: runc"), &c).is_err());
        assert!(
            validate_profile(
                &profile("image: img:1\nruntimeClassName: runc\ndocker: {enabled: false}"),
                &c
            )
            .is_ok()
        );
    }
}
