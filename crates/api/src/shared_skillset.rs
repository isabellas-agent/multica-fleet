//! `SharedSkillset`: a skill set defined by the admins in `fleet-system` and available read-only
//! to the OIDC groups it lists (empty: everyone), like `McpServer`. A skill set holds markdown
//! skills (`name -> content`). The controller resolves the allowed shared sets into the account's
//! `env-profiles` Secret (`shared-skillsets`), where the machine's `agent-env-profile` installs
//! the sets an agent picks; the portal only lists them (no writes).

use std::collections::BTreeMap;

use kube::{CustomResource, ResourceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Largest skill content, matching the portal editor's limit.
pub const MAX_SKILL_BYTES: usize = 256 * 1024;
/// Most skills in one set, matching the portal's limit.
pub const MAX_SKILLS_PER_SET: usize = 200;

#[derive(CustomResource, Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "fleet.multica-community.github.io",
    version = "v1alpha1",
    kind = "SharedSkillset",
    namespaced,
    shortname = "fss",
    category = "fleet",
    printcolumn(
        name = "Description",
        type_ = "string",
        json_path = ".spec.description"
    ),
    printcolumn(name = "Groups", type_ = "string", json_path = ".spec.groups")
)]
#[serde(rename_all = "camelCase")]
pub struct SharedSkillsetSpec {
    /// One line shown to users.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// OIDC groups whose members may use the set; empty: every user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// Markdown skills of the set: `<skill name>: <markdown content>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, String>,
}

/// Set and skill names: a letter or digit first, then letters, digits, `_`, `-`, `.`.
pub fn valid_name(n: &str) -> bool {
    let mut c = n.chars();
    n.len() <= 64
        && c.next().is_some_and(|f| f.is_ascii_alphanumeric())
        && c.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        && !n.contains("..")
        && !n.ends_with('.')
}

/// Prefix of the names under which a user's own skill sets are offered and stored in agent
/// profiles; keeps them apart from admin-managed `SharedSkillset`s (names starting with it are
/// rejected).
pub const USER_PREFIX: &str = "user-";

/// Name a personal skill set (stored as `name`) goes by in agent profiles and on the machine.
pub fn user_name(name: &str) -> String {
    format!("{USER_PREFIX}{name}")
}

/// Short name of a personal skill set, so that `user-<name>` stays a valid skill set name.
pub fn valid_user_name(n: &str) -> bool {
    n.len() <= 64 - USER_PREFIX.len() && valid_name(n)
}

/// Consistency check; an invalid set is never handed to a machine or shown to users.
pub fn validate(name: &str, s: &SharedSkillsetSpec) -> Result<(), String> {
    if !valid_name(name) {
        return Err("name: letters, digits, `_`, `-` and `.` (at most 64 characters)".into());
    }
    if name.starts_with(USER_PREFIX) {
        return Err(format!(
            "name: the prefix `{USER_PREFIX}` is reserved for users' own skill sets"
        ));
    }
    if s.skills.len() > MAX_SKILLS_PER_SET {
        return Err(format!("at most {MAX_SKILLS_PER_SET} skills per set"));
    }
    for (skill, content) in &s.skills {
        if !valid_name(skill) {
            return Err(format!(
                "skill {skill:?}: letters, digits, `_`, `-` and `.` (at most 64 characters)"
            ));
        }
        if content.len() > MAX_SKILL_BYTES {
            return Err(format!(
                "skill {skill}: a skill may be {} KiB at most",
                MAX_SKILL_BYTES / 1024
            ));
        }
    }
    Ok(())
}

/// A user in one of `groups` may use the set (no groups: everyone).
pub fn allowed(s: &SharedSkillsetSpec, groups: &[String]) -> bool {
    s.groups.is_empty() || s.groups.iter().any(|g| groups.contains(g))
}

/// The shared skill sets an account may use, as written to the profiles Secret:
/// `{"<set>": {"description": "...", "skills": {"<skill>": "<markdown>"}}}`. `None` when none apply.
pub fn resolve(all: &[SharedSkillset], groups: &[String]) -> Option<Value> {
    let mut out = Map::new();
    let mut list: Vec<_> = all
        .iter()
        .filter(|s| allowed(&s.spec, groups) && validate(&s.name_any(), &s.spec).is_ok())
        .collect();
    list.sort_by_key(|s| s.name_any());
    for s in list {
        out.insert(
            s.name_any(),
            json!({
                "description": s.spec.description,
                "skills": s.spec.skills,
            }),
        );
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(name: &str, yaml: &str) -> SharedSkillset {
        SharedSkillset::new(name, serde_yaml::from_str(yaml).unwrap())
    }

    #[test]
    fn validates_names_limits_and_groups() {
        let ok = shared(
            "team",
            "description: Team skills\ngroups: [dev]\nskills:\n  review: |\n    # Review\n  ci.md: ok\n",
        );
        assert_eq!(validate("team", &ok.spec), Ok(()));
        assert!(allowed(&ok.spec, &["dev".into()]));
        assert!(!allowed(&ok.spec, &["ops".into()]));
        assert!(allowed(&shared("open", "skills: {a: b}").spec, &[]));
        let mut bad = ok.spec.clone();
        bad.skills.insert("../x".into(), "x".into());
        assert!(validate("team", &bad).is_err());
        let mut bad = ok.spec.clone();
        bad.skills
            .insert("big".into(), "x".repeat(MAX_SKILL_BYTES + 1));
        assert!(validate("team", &bad).is_err());
        assert!(validate("Bad Name", &ok.spec).is_err());
        assert!(validate("user-team", &ok.spec).is_err());
        assert!(valid_user_name("ops"));
        assert!(!valid_user_name(&"x".repeat(60)));
        assert_eq!(user_name("ops"), "user-ops");
        let mut many = ok.spec.clone();
        many.skills = (0..=MAX_SKILLS_PER_SET)
            .map(|i| (format!("s{i}"), "x".into()))
            .collect();
        assert!(validate("team", &many).is_err());
    }

    #[test]
    fn resolves_only_allowed_valid_sets() {
        let all = [
            shared("team", "groups: [dev]\nskills: {review: '# Review'}"),
            shared("open", "description: Everyone\nskills: {help: '# Help'}"),
            shared("broken", "groups: [dev]\nskills: {'': x}"),
        ];
        let dev = resolve(&all, &["dev".into()]).unwrap();
        assert_eq!(dev["team"]["skills"]["review"], "# Review");
        assert_eq!(dev["open"]["description"], "Everyone");
        assert!(dev.get("broken").is_none());
        let other = resolve(&all, &[]).unwrap();
        assert!(other.get("team").is_none() && other.get("open").is_some());
        let none = resolve(&all[0..1], &[]);
        assert!(none.is_none());
    }
}
