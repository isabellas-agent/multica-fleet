//! Read-only views of admin-defined `SharedSkillset` resources (system namespace). The portal never
//! writes them: users see the sets their OIDC groups allow (admins also see invalid/unavailable
//! ones), can read their markdown skills on the Skills page and pick them in agent profiles.

use api::SharedSkillset;
use api::shared_skillset;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use crate::AppState;

/// One markdown skill of a shared skill set.
#[derive(Clone, Debug, PartialEq)]
pub struct SharedSkillView {
    pub name: String,
    pub content: String,
}

/// A shared skill set as the pages show it.
#[derive(Clone, Debug, PartialEq)]
pub struct SharedSkillsetView {
    pub name: String,
    pub description: String,
    pub groups: Vec<String>,
    pub skills: Vec<SharedSkillView>,
    /// The viewer's groups allow it and the resource is valid.
    pub available: bool,
    pub valid: Result<(), String>,
}

pub fn view(s: &SharedSkillset, groups: &[String]) -> SharedSkillsetView {
    let name = s.name_any();
    let valid = shared_skillset::validate(&name, &s.spec);
    let available = shared_skillset::allowed(&s.spec, groups) && valid.is_ok();
    SharedSkillsetView {
        name,
        description: s.spec.description.clone(),
        groups: s.spec.groups.clone(),
        skills: s
            .spec
            .skills
            .iter()
            .map(|(name, content)| SharedSkillView {
                name: name.clone(),
                content: content.clone(),
            })
            .collect(),
        available,
        valid,
    }
}

/// Sets to show: users only the valid ones their groups allow; admins all with their status.
pub fn system_views(
    all: &[SharedSkillset],
    groups: &[String],
    admin: bool,
) -> Vec<SharedSkillsetView> {
    let mut views: Vec<_> = all
        .iter()
        .map(|s| view(s, groups))
        .filter(|v| admin || v.available)
        .collect();
    views.sort_by(|a, b| a.name.cmp(&b.name));
    views
}

/// Names users in `groups` may pick in agent profiles (valid and allowed), sorted.
pub fn allowed_names(all: &[SharedSkillset], groups: &[String]) -> Vec<String> {
    let mut names: Vec<String> = system_views(all, groups, false)
        .into_iter()
        .map(|v| v.name)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// All `SharedSkillset` resources in the system namespace (sorted).
pub async fn all(st: &AppState) -> Result<Vec<SharedSkillset>, crate::AppError> {
    let mut items =
        Api::<SharedSkillset>::namespaced(st.0.kube.clone(), &st.0.config.system_namespace)
            .list(&ListParams::default())
            .await
            .map_err(crate::AppError::kube)?
            .items;
    items.sort_by_key(|s| s.name_any());
    Ok(items)
}

/// Find an allowed, valid set by resource name.
pub fn find_allowed<'a>(
    all: &'a [SharedSkillset],
    name: &str,
    groups: &[String],
) -> Option<&'a SharedSkillset> {
    all.iter().find(|s| {
        let n = s.name_any();
        n == name
            && shared_skillset::allowed(&s.spec, groups)
            && shared_skillset::validate(&n, &s.spec).is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(name: &str, yaml: &str) -> SharedSkillset {
        SharedSkillset::new(name, serde_yaml::from_str(yaml).unwrap())
    }

    #[test]
    fn views_filter_by_group_and_validity() {
        let all = [
            shared("open", "description: Open\nskills: {help: '# Help'}"),
            shared("dev", "groups: [dev]\nskills: {review: '# Review'}"),
            shared("broken", "skills: {'bad/name': x}"),
        ];
        let user: Vec<_> = system_views(&all, &[], false)
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(user, ["open"]);
        let admin: Vec<_> = system_views(&all, &[], true)
            .into_iter()
            .map(|v| (v.name, v.available))
            .collect();
        assert_eq!(
            admin,
            [
                ("broken".to_string(), false),
                ("dev".to_string(), false),
                ("open".to_string(), true)
            ]
        );
        assert_eq!(allowed_names(&all, &["dev".into()]), ["dev", "open"]);
        assert!(find_allowed(&all, "dev", &["dev".into()]).is_some());
        assert!(find_allowed(&all, "dev", &[]).is_none());
    }
}
