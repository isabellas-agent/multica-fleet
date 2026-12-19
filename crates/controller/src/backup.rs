//! Applies the per-volume backup objects of `FLEET_BACKUP_OBJECTS` (see `api::backup`).
//!
//! Each rendered object gets the PVC as owner, so Kubernetes deletes it together with the volume
//! (machine deleted with `Delete`, or a kept volume expired). Objects are applied with server-side
//! apply every round; objects a changed template no longer renders are not pruned — they carry the
//! label `fleet.multica-community.github.io/backup-of=<pvc>` for a manual cleanup.

use std::collections::HashMap;
use std::sync::Mutex;

use api::backup::BackupVars;
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kube::api::{Api, ApiResource, DynamicObject, GroupVersionKind, Patch, PatchParams};
use kube::{Resource, ResourceExt};
use serde_json::{Value, json};

use crate::Ctx;
use crate::account::MANAGER;

/// Discovered API resources of the template's kinds (`apiVersion/kind` → resource).
#[derive(Default)]
pub struct KindCache(Mutex<HashMap<String, ApiResource>>);

/// `group/version` + kind → GVK (`v1` is the core group).
pub fn gvk(api_version: &str, kind: &str) -> GroupVersionKind {
    match api_version.split_once('/') {
        Some((g, v)) => GroupVersionKind::gvk(g, v, kind),
        None => GroupVersionKind::gvk("", api_version, kind),
    }
}

/// Adds the PVC as owner (no controller flag: the backup tool may own the object as well).
pub fn with_owner(mut obj: Value, pvc: &PersistentVolumeClaim) -> Value {
    let owner = json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "name": pvc.name_any(),
        "uid": pvc.meta().uid.clone().unwrap_or_default(),
    });
    if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.insert("ownerReferences".into(), json!([owner]));
    }
    obj
}

async fn resource(ctx: &Ctx, api_version: &str, kind: &str) -> Result<ApiResource, String> {
    let key = format!("{api_version}/{kind}");
    if let Some(ar) = ctx.backup_kinds.0.lock().unwrap().get(&key) {
        return Ok(ar.clone());
    }
    let (ar, _) = kube::discovery::pinned_kind(&ctx.client, &gvk(api_version, kind))
        .await
        .map_err(|e| format!("{key} not found in the cluster: {e}"))?;
    ctx.backup_kinds.0.lock().unwrap().insert(key, ar.clone());
    Ok(ar)
}

/// Renders and applies the objects for one PVC; returns the errors (empty = all applied).
pub async fn apply_objects(
    ctx: &Ctx,
    pvc: &PersistentVolumeClaim,
    vars: &BackupVars<'_>,
) -> Vec<String> {
    let objs = match ctx.config.backup.render(vars) {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!(pvc = %pvc.name_any(), error = %e, "rendering backup template failed");
            return vec![format!("backup template: {e}")];
        }
    };
    let mut errors = vec![];
    for obj in objs {
        let (Some(api_version), Some(kind), Some(name)) = (
            obj["apiVersion"].as_str().map(String::from),
            obj["kind"].as_str().map(String::from),
            obj["metadata"]["name"].as_str().map(String::from),
        ) else {
            continue; // checked by `render`
        };
        let res = async {
            let ar = resource(ctx, &api_version, &kind).await?;
            let api =
                Api::<DynamicObject>::namespaced_with(ctx.client.clone(), vars.namespace, &ar);
            let params = PatchParams::apply(MANAGER).force();
            api.patch(&name, &params, &Patch::Apply(&with_owner(obj, pvc)))
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        match res {
            Ok(_) => {
                ctx.metrics
                    .backup_objects_applied
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(e) => {
                ctx.metrics
                    .backup_objects_failed
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::warn!(pvc = %pvc.name_any(), %kind, %name, error = %e, "applying backup object failed");
                errors.push(format!("backup {kind} {name}: {e}"));
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gvk_of_core_and_group_kinds() {
        let g = gvk("volsync.backube/v1alpha1", "ReplicationSource");
        assert_eq!(
            (g.group.as_str(), g.version.as_str()),
            ("volsync.backube", "v1alpha1")
        );
        let g = gvk("v1", "ConfigMap");
        assert_eq!(
            (g.group.as_str(), g.version.as_str(), g.kind.as_str()),
            ("", "v1", "ConfigMap")
        );
    }

    #[test]
    fn owner_is_the_pvc() {
        let pvc: PersistentVolumeClaim =
            serde_json::from_value(json!({"metadata": {"name": "web-home", "uid": "u1"}})).unwrap();
        let o = with_owner(json!({"metadata": {"name": "x"}}), &pvc);
        assert_eq!(
            o["metadata"]["ownerReferences"][0]["kind"],
            "PersistentVolumeClaim"
        );
        assert_eq!(o["metadata"]["ownerReferences"][0]["name"], "web-home");
        assert_eq!(o["metadata"]["ownerReferences"][0]["uid"], "u1");
    }
}
