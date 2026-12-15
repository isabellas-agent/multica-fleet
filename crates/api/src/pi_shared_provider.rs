//! `PiSharedProvider`: a declarative shared model provider for Pi and Oh My Pi (OMP). Admins define them in
//! `fleet-system`, each assigned to one or more OIDC groups (empty: everyone). The controller
//! merges all providers the account's groups may use into the `providers` map of Pi's/OMP's
//! `models.json` and puts it into the account's agent-profiles Secret; the machine copies it to
//! `~/.pi/agent/models.json` and `~/.omp/agent/models.json` so the model picker and tasks see the
//! configured models.

use std::collections::BTreeMap;

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(CustomResource, Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "fleet.niki-on-github.github.io",
    version = "v1alpha1",
    kind = "PiSharedProvider",
    namespaced,
    shortname = "fpsp",
    category = "fleet",
    printcolumn(name = "API", type_ = "string", json_path = ".spec.api"),
    printcolumn(name = "Groups", type_ = "string", json_path = ".spec.groups")
)]
#[serde(rename_all = "camelCase")]
pub struct PiSharedProviderSpec {
    /// One line shown to admins.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// OIDC groups whose members get this provider; empty: every user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// OpenAI-compatible (or native Pi) API base URL, e.g. `https://llm.example/v1`.
    pub base_url: String,
    /// Pi API adapter, e.g. `openai-completions`.
    pub api: String,
    /// API key or environment placeholder, e.g. `$LLM_API_KEY` / `${LLM_API_KEY}`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    /// Passed through to Pi as `compat` (e.g. `{supportsDeveloperRole: false}`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compat: BTreeMap<String, bool>,
    /// Hand-maintained model catalog (Pi has no dynamic model discovery).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<PiModel>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PiModel {
    /// Model id sent to the provider.
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    /// Modalities the model accepts, e.g. `["text"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<PiCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PiCost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

/// Consistency check; an invalid provider is never handed to a machine.
pub fn validate(s: &PiSharedProviderSpec) -> Result<(), String> {
    if s.base_url.trim().is_empty() {
        return Err("baseUrl is required".into());
    }
    if !(s.base_url.starts_with("http://")
        || s.base_url.starts_with("https://")
        || s.base_url.contains("${"))
    {
        return Err("baseUrl must start with http(s):// or contain a ${VAR} placeholder".into());
    }
    if s.api.trim().is_empty() {
        return Err("api is required (e.g. openai-completions)".into());
    }
    if s.models.is_empty() {
        return Err("models: add at least one model".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for m in &s.models {
        if m.id.trim().is_empty() {
            return Err("models: every model needs an id".into());
        }
        if !seen.insert(m.id.trim()) {
            return Err(format!("models: duplicate id {:?}", m.id));
        }
    }
    Ok(())
}

/// A user in one of `groups` may use the provider (no groups: everyone).
pub fn allowed(s: &PiSharedProviderSpec, groups: &[String]) -> bool {
    s.groups.is_empty() || s.groups.iter().any(|g| groups.contains(g))
}

/// One provider entry in Pi's `models.json` shape.
pub fn provider_config(_name: &str, s: &PiSharedProviderSpec) -> Value {
    let mut m = Map::new();
    m.insert("baseUrl".into(), json!(s.base_url.trim()));
    m.insert("api".into(), json!(s.api.trim()));
    if !s.api_key.trim().is_empty() {
        m.insert("apiKey".into(), json!(s.api_key.trim()));
    }
    if !s.compat.is_empty() {
        m.insert("compat".into(), json!(s.compat));
    }
    let models: Vec<Value> = s
        .models
        .iter()
        .map(|model| {
            let mut out = Map::new();
            out.insert("id".into(), json!(model.id.trim()));
            if !model.name.trim().is_empty() {
                out.insert("name".into(), json!(model.name.trim()));
            }
            if let Some(r) = model.reasoning {
                out.insert("reasoning".into(), json!(r));
            }
            if !model.input.is_empty() {
                out.insert("input".into(), json!(model.input));
            }
            if let Some(c) = &model.cost {
                let mut cost = Map::new();
                if let Some(v) = c.input {
                    cost.insert("input".into(), json!(v));
                }
                if let Some(v) = c.output {
                    cost.insert("output".into(), json!(v));
                }
                if let Some(v) = c.cache_read {
                    cost.insert("cacheRead".into(), json!(v));
                }
                if let Some(v) = c.cache_write {
                    cost.insert("cacheWrite".into(), json!(v));
                }
                if !cost.is_empty() {
                    out.insert("cost".into(), Value::Object(cost));
                }
            }
            if let Some(v) = model.context_window {
                out.insert("contextWindow".into(), json!(v));
            }
            if let Some(v) = model.max_tokens {
                out.insert("maxTokens".into(), json!(v));
            }
            Value::Object(out)
        })
        .collect();
    m.insert("models".into(), json!(models));
    Value::Object(m)
}

/// Merges all providers the account's groups may use into the Pi `models.json` document
/// (`{"providers": {...}}`), sorted by resource name. `None` when none apply.
pub fn resolve(providers: &[PiSharedProvider], groups: &[String]) -> Option<Value> {
    let mut out = Map::new();
    let mut list: Vec<_> = providers
        .iter()
        .filter(|p| allowed(&p.spec, groups) && validate(&p.spec).is_ok())
        .collect();
    list.sort_by_key(|p| p.metadata.name.clone().unwrap_or_default());
    for p in list {
        let name = p.metadata.name.clone().unwrap_or_default();
        out.insert(name.clone(), provider_config(&name, &p.spec));
    }
    (!out.is_empty()).then(|| json!({ "providers": out }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, yaml: &str) -> PiSharedProvider {
        PiSharedProvider::new(name, serde_yaml::from_str(yaml).unwrap())
    }

    #[test]
    fn validates_and_merges_by_group() {
        let yaml = r#"
baseUrl: https://llm.example/v1
api: openai-completions
apiKey: $LLM_API_KEY
compat: {supportsDeveloperRole: false}
models:
  - id: qwen-coder
    name: Qwen Coder
    reasoning: false
    input: [text]
    cost: {input: 0, output: 0}
    contextWindow: 128000
    maxTokens: 16384
groups: [dev]
"#;
        let p = provider("gateway", yaml);
        assert_eq!(validate(&p.spec), Ok(()));
        assert_eq!(
            resolve(std::slice::from_ref(&p), &["dev".into()]).unwrap()["providers"]["gateway"]["baseUrl"],
            "https://llm.example/v1"
        );
        assert!(
            resolve(std::slice::from_ref(&p), &["other".into()]).is_none(),
            "group mismatch"
        );
        assert!(
            resolve(std::slice::from_ref(&p), &[]).is_none(),
            "empty groups on provider means everyone, not on requester"
        );
        let public = provider("public", &yaml.replace("groups: [dev]", ""));
        assert!(resolve(&[public], &[]).is_some());
        for bad in [
            "baseUrl: https://x\napi: ''\nmodels: [{id: m}]",
            "baseUrl: ftp://x\napi: x\nmodels: [{id: m}]",
            "baseUrl: https://x\napi: x\nmodels: []",
            "baseUrl: https://x\napi: x\nmodels: [{id: m}, {id: m}]",
        ] {
            let p = provider("bad", bad);
            assert!(validate(&p.spec).is_err(), "{bad}");
        }
        let empty = PiSharedProvider::new("bad", PiSharedProviderSpec::default());
        assert!(validate(&empty.spec).is_err());
        let c = provider_config("g", &provider("g", yaml).spec);
        assert_eq!(c["compat"]["supportsDeveloperRole"], false);
        assert_eq!(c["models"][0]["contextWindow"], 128000);
    }
}
