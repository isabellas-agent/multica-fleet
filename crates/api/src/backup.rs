//! Backup hooks for machine volumes (`FLEET_BACKUP_*`), independent of the backup tool.
//!
//! multica-fleet does not back anything up itself. It marks the machine volumes so that whatever
//! backup controller the cluster runs can pick them up:
//!
//! - **labels / annotations** on the selected PVCs — for tools that select claims themselves
//!   (Velero label selectors, K8up `k8up.io/backup`, Longhorn recurring-job labels,
//!   snapscheduler, Kasten policies, …), and on the other machine PVCs to exclude them;
//! - **objects** rendered from a YAML template per selected PVC — for tools that need one object
//!   per claim (VolSync `ReplicationSource`, a `VolumeSnapshot` schedule CR, …). The controller
//!   applies them next to the PVC with the PVC as owner, so they disappear with the volume.

use std::collections::BTreeMap;

use serde_json::Value;

/// Volumes of a machine that can be backed up.
pub const BACKUP_VOLUMES: [&str; 3] = ["home", "data", "docker"];

/// Label on every rendered backup object: the PVC it belongs to.
pub const BACKUP_OF_LABEL: &str = "fleet.multica-community.github.io/backup-of";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackupConfig {
    /// Machine volumes to back up (`home`, `data`, `docker`); empty = backups off.
    pub volumes: Vec<String>,
    /// Labels / annotations on the selected PVCs.
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    /// Labels / annotations on the machine PVCs that are *not* selected (e.g. `k8up.io/backup: "false"`).
    pub exclude_labels: BTreeMap<String, String>,
    pub exclude_annotations: BTreeMap<String, String>,
    /// YAML template (one or more documents) applied per selected PVC; see [`render`].
    pub objects: Option<String>,
}

/// Placeholders a template may use.
pub struct BackupVars<'a> {
    pub namespace: &'a str,
    pub pvc: &'a str,
    pub machine: &'a str,
    pub account: &'a str,
    pub volume: &'a str,
}

impl BackupConfig {
    pub fn enabled(&self) -> bool {
        !self.volumes.is_empty()
    }

    pub fn selects(&self, volume: &str) -> bool {
        self.volumes.iter().any(|v| v == volume)
    }

    /// Labels and annotations a machine volume gets.
    pub fn metadata_for(
        &self,
        volume: &str,
    ) -> (&BTreeMap<String, String>, &BTreeMap<String, String>) {
        if self.selects(volume) {
            (&self.labels, &self.annotations)
        } else if self.enabled() {
            (&self.exclude_labels, &self.exclude_annotations)
        } else {
            static EMPTY: BTreeMap<String, String> = BTreeMap::new();
            (&EMPTY, &EMPTY)
        }
    }

    /// The template's objects for one PVC (empty without a template).
    pub fn render(&self, vars: &BackupVars) -> Result<Vec<Value>, String> {
        match &self.objects {
            Some(t) => render(t, vars),
            None => Ok(vec![]),
        }
    }
}

/// Renders a template: replaces `${NAMESPACE}`, `${PVC}`, `${MACHINE}`, `${ACCOUNT}`, `${VOLUME}`,
/// parses every YAML document and checks `apiVersion`, `kind` and `metadata.name`. The namespace
/// is always the PVC's (an owner reference cannot cross namespaces).
pub fn render(template: &str, v: &BackupVars) -> Result<Vec<Value>, String> {
    let text = template
        .replace("${NAMESPACE}", v.namespace)
        .replace("${PVC}", v.pvc)
        .replace("${MACHINE}", v.machine)
        .replace("${ACCOUNT}", v.account)
        .replace("${VOLUME}", v.volume);
    let mut out = vec![];
    for (i, doc) in serde_yaml::Deserializer::from_str(&text).enumerate() {
        let value: Value =
            serde::Deserialize::deserialize(doc).map_err(|e| format!("document {}: {e}", i + 1))?;
        if value.is_null() {
            continue; // empty document (`---` at the end)
        }
        let Value::Object(mut obj) = value else {
            return Err(format!("document {}: not a mapping", i + 1));
        };
        for field in ["apiVersion", "kind"] {
            if !obj.get(field).is_some_and(Value::is_string) {
                return Err(format!("document {}: {field} missing", i + 1));
            }
        }
        let meta = obj
            .entry("metadata")
            .or_insert_with(|| Value::Object(Default::default()));
        let Value::Object(meta) = meta else {
            return Err(format!("document {}: metadata is not a mapping", i + 1));
        };
        if !meta.get("name").is_some_and(Value::is_string) {
            return Err(format!("document {}: metadata.name missing", i + 1));
        }
        meta.insert("namespace".into(), Value::String(v.namespace.into()));
        let labels = meta
            .entry("labels")
            .or_insert_with(|| Value::Object(Default::default()));
        if let Value::Object(labels) = labels {
            labels.insert(BACKUP_OF_LABEL.into(), Value::String(v.pvc.into()));
        }
        out.push(Value::Object(obj));
    }
    Ok(out)
}

/// Parses a `FLEET_BACKUP_*_LABELS` / `_ANNOTATIONS` value: a JSON object of strings, or
/// `key=value,key2=value2`.
pub fn parse_string_map(v: &str) -> Option<BTreeMap<String, String>> {
    let v = v.trim();
    if v.starts_with('{') {
        let map: serde_json::Map<String, Value> = serde_json::from_str(v).ok()?;
        return map
            .into_iter()
            .map(|(k, v)| match v {
                Value::String(s) => Some((k, s)),
                Value::Bool(b) => Some((k, b.to_string())),
                Value::Number(n) => Some((k, n.to_string())),
                _ => None,
            })
            .collect();
    }
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()).then(|| (k.to_string(), v.trim().to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> BackupVars<'static> {
        BackupVars {
            namespace: "fleet-alice",
            pvc: "web-home",
            machine: "web",
            account: "alice",
            volume: "home",
        }
    }

    #[test]
    fn string_maps_as_json_or_pairs() {
        let want = BTreeMap::from([
            ("k8up.io/backup".to_string(), "true".to_string()),
            ("a".to_string(), "1".to_string()),
        ]);
        assert_eq!(
            parse_string_map(r#"{"k8up.io/backup": true, "a": 1}"#),
            Some(want.clone())
        );
        assert_eq!(parse_string_map("k8up.io/backup=true, a=1"), Some(want));
        assert_eq!(parse_string_map(""), Some(BTreeMap::new()));
        assert_eq!(parse_string_map("novalue"), None);
        assert_eq!(parse_string_map(r#"{"a": {"b": 1}}"#), None);
    }

    #[test]
    fn template_renders_per_pvc() {
        let t = "apiVersion: volsync.backube/v1alpha1\nkind: ReplicationSource\nmetadata:\n  name: ${PVC}-backup\n  namespace: elsewhere\nspec:\n  sourcePVC: ${PVC}\n  restic: {repository: restic-${ACCOUNT}-${MACHINE}-${VOLUME}}\n---\n";
        let objs = render(t, &vars()).unwrap();
        assert_eq!(objs.len(), 1);
        let o = &objs[0];
        assert_eq!(o["metadata"]["name"], "web-home-backup");
        assert_eq!(o["metadata"]["namespace"], "fleet-alice");
        assert_eq!(o["metadata"]["labels"][BACKUP_OF_LABEL], "web-home");
        assert_eq!(o["spec"]["sourcePVC"], "web-home");
        assert_eq!(o["spec"]["restic"]["repository"], "restic-alice-web-home");
    }

    #[test]
    fn template_errors() {
        assert!(render("kind: X\nmetadata: {name: a}", &vars()).is_err());
        assert!(render("apiVersion: v1\nkind: X", &vars()).is_err());
        assert!(render("- a", &vars()).is_err());
        assert!(render("a: [", &vars()).is_err());
    }

    #[test]
    fn metadata_for_selected_and_other_volumes() {
        let c = BackupConfig {
            volumes: vec!["home".into()],
            annotations: BTreeMap::from([("k8up.io/backup".into(), "true".into())]),
            exclude_annotations: BTreeMap::from([("k8up.io/backup".into(), "false".into())]),
            ..Default::default()
        };
        assert_eq!(c.metadata_for("home").1["k8up.io/backup"], "true");
        assert_eq!(c.metadata_for("data").1["k8up.io/backup"], "false");
        let off = BackupConfig {
            exclude_annotations: c.exclude_annotations.clone(),
            ..Default::default()
        };
        assert!(off.metadata_for("data").1.is_empty());
    }
}
