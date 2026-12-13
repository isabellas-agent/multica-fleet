//! Model picker for agents: the list of models the runtimes of a provider offer.
//!
//! The catalogue is configuration, so a new CLI or provider needs no code: `FLEET_PORTAL_MODELS_FILE`
//! (chart `portal.models`) is a YAML mapping of runtime provider → model ids, `"*"` is the fallback
//! for every provider that has no entry. Built-in defaults cover the CLIs of the machine image
//! (see `images/machine/.../versions.sh`). The agents page renders the list as a datalist next to a
//! free-text field: pick one from the list, or type a model that is not listed (empty = the CLI's
//! default).

use std::collections::BTreeMap;

use serde::Deserialize;

/// Provider → model ids. `"*"` = fallback for providers without an entry.
pub type Catalogue = BTreeMap<String, Vec<String>>;

/// Built-in defaults: what the machine image's CLIs know without configuration.
pub fn defaults() -> Catalogue {
    BTreeMap::from([
        (
            "claude".to_string(),
            ["opus", "sonnet", "haiku"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        (
            "opencode".to_string(),
            ["anthropic/claude-sonnet-4-5", "opencode/grok-code"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
    ])
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    models: BTreeMap<String, Vec<String>>,
}

/// Parses the models file; entries replace the defaults per provider (an empty list hides the
/// picker for that provider).
pub fn parse(yaml: &str) -> Result<Catalogue, String> {
    let f: File = serde_yaml::from_str(yaml).map_err(|e| e.to_string())?;
    Ok(f.models)
}

/// Catalogue from the file if there is one (or empty = built-in defaults).
pub fn load(file: Option<&str>) -> Result<Catalogue, String> {
    match file {
        Some(path) => parse(&std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?),
        None => Ok(defaults()),
    }
}

/// Models offered for a provider: its entry, else `"*"`, else none.
pub fn for_provider<'a>(catalogue: &'a Catalogue, provider: &str) -> &'a [String] {
    catalogue
        .get(provider)
        .or_else(|| catalogue.get("*"))
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The union of several provider lists, for a form that creates an agent before the user picks a
/// runtime (or after they changed it; the field stays free text).
pub fn union(catalogue: &Catalogue, providers: &[String]) -> Vec<String> {
    let mut out: Vec<String> = providers
        .iter()
        .flat_map(|p| for_provider(catalogue, p).iter().cloned())
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_and_fallback() {
        let mut c = defaults();
        assert_eq!(
            for_provider(&c, "claude"),
            [
                "opus".to_string(),
                "sonnet".to_string(),
                "haiku".to_string()
            ]
        );
        assert!(for_provider(&c, "codex").is_empty());
        c.insert("*".into(), vec!["gpt-5".into()]);
        assert_eq!(for_provider(&c, "codex"), ["gpt-5".to_string()]);
        assert_eq!(
            union(&c, &["claude".into(), "codex".into()]),
            ["gpt-5", "haiku", "opus", "sonnet"]
        );
    }

    #[test]
    fn file_replaces_per_provider() {
        let c = parse("models:\n  claude: [opus]\n  pi: [a, b]\n").unwrap();
        assert_eq!(for_provider(&c, "claude"), ["opus".to_string()]);
        assert_eq!(for_provider(&c, "pi").len(), 2);
        assert!(parse("models: [").is_err());
    }
}
