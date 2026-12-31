//! The skills that ship in the thread image (ADR-0094 decision 4), listed read-only next to the
//! library. The table is code, not a read of the machine; a test keeps the Wrapt rows equal to
//! `sdks/agent-plugin/skills/`. Library names equal to one of these are refused.

use wrapt_threads_api::{BuiltInOrigin, SkillSource, SkillSummary};

use crate::grants::CompanyModule;

/// One image skill.
pub(crate) struct BuiltIn {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) origin: BuiltInOrigin,
    /// The company module the skill is about: without it on the server there is no such skill.
    pub(crate) module: Option<CompanyModule>,
}

/// The image skills of the Wrapt plugin.
pub(crate) const BUILT_INS: &[BuiltIn] = &[
    BuiltIn {
        name: "wrapt-context",
        description: "Use to get company context from Wrapt before guessing. Search first, resolve refs such as TH-14, follow links, and cite the refs you used. Also use when a request mentions a ref, or when you need to know what the company already decided or wrote down.",
        origin: BuiltInOrigin::Wrapt,
        module: None,
    },
    BuiltIn {
        name: "wrapt-writes",
        description: "Use before changing anything in Wrapt through a write tool. Covers applied versus proposed changes, the required idempotency key, giving a reason and a confidence, retries, and what to do when a change is refused. Read it whenever a Wrapt tool that creates or updates something appears in your tool list.",
        origin: BuiltInOrigin::Wrapt,
        module: None,
    },
    BuiltIn {
        name: "campaigns-plan",
        description: "Use to read marketing campaigns in Wrapt and to draft a campaign plan for review. Covers reading campaigns, performance, leads and spend, filing a whole plan as one proposal with campaigns.create, which campaign writes apply at once and which wait for a person, and why a goal needs the product:read scope. No mail or message is ever sent.",
        origin: BuiltInOrigin::Wrapt,
        module: Some(CompanyModule::Campaigns),
    },
];

/// The image skills of a server with the company modules `modules`.
fn on(modules: &[CompanyModule]) -> impl Iterator<Item = &'static BuiltIn> {
    BUILT_INS
        .iter()
        .filter(|b| b.module.is_none_or(|m| modules.contains(&m)))
}

/// Whether `name` (any case) is an image skill.
pub(crate) fn is_reserved(modules: &[CompanyModule], name: &str) -> bool {
    on(modules).any(|b| b.name.eq_ignore_ascii_case(name))
}

/// The names of the image skills, for the plugins service: a content plugin's skill with one of
/// these names is dropped (the core wins).
#[must_use]
pub fn names(modules: &[CompanyModule]) -> Vec<String> {
    on(modules).map(|b| b.name.to_owned()).collect()
}

/// The image skills as list rows.
pub(crate) fn summaries(modules: &[CompanyModule]) -> Vec<SkillSummary> {
    on(modules)
        .map(|b| SkillSummary {
            id: None,
            name: b.name.to_owned(),
            description: b.description.to_owned(),
            source: SkillSource::BuiltIn,
            origin: Some(b.origin),
            latest_version: None,
            version: None,
            updated_at: None,
            updated_by: None,
            deleted_at: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    #[test]
    fn wrapt_rows_match_the_agent_plugin_skills() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../sdks/agent-plugin/skills");
        let on_disk: BTreeSet<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().join("SKILL.md").is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let listed: BTreeSet<String> = BUILT_INS
            .iter()
            .filter(|b| b.origin == BuiltInOrigin::Wrapt)
            .map(|b| b.name.to_owned())
            .collect();
        assert_eq!(listed, on_disk);
        // The description is the frontmatter's.
        for b in BUILT_INS
            .iter()
            .filter(|b| b.origin == BuiltInOrigin::Wrapt)
        {
            let md = std::fs::read_to_string(dir.join(b.name).join("SKILL.md")).unwrap();
            let front = crate::skills_format::parse_frontmatter(&md).unwrap();
            assert_eq!(front.name, b.name);
            assert_eq!(front.description, b.description, "{}", b.name);
        }
    }

    /// What a plugin adds is in a file of its own beside the skill (`plugins/<plugin>.md`), so an
    /// image for a server without the plugin leaves the file out and the agent is told nothing
    /// about it.
    #[test]
    fn the_skills_of_the_core_name_no_tool_of_a_plugin() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../sdks/agent-plugin/skills");
        for b in BUILT_INS.iter().filter(|b| b.module.is_none()) {
            let md = std::fs::read_to_string(dir.join(b.name).join("SKILL.md")).unwrap();
            for module in CompanyModule::ALL {
                let module = module.as_str();
                for named in [
                    format!("`{module}."),
                    format!("`{module}_"),
                    format!("wrapt {module} "),
                ] {
                    assert!(!md.contains(&named), "{}: {named}", b.name);
                }
            }
            for key in ["T-", "N-", "M-", "B-", "MC-", "C-", "D-", "P-"] {
                let named = md
                    .match_indices(key)
                    .any(|(at, _)| !md[..at].ends_with(char::is_alphanumeric));
                assert!(!named, "{} gives a {key} ref as an example", b.name);
            }
        }
    }

    #[test]
    fn names_are_valid_unique_and_reserved_ignoring_case() {
        let mut seen = BTreeSet::new();
        for b in BUILT_INS {
            assert!(crate::skills_format::valid_name(b.name), "{}", b.name);
            assert!(seen.insert(b.name), "{}", b.name);
        }
        assert!(!is_reserved(CompanyModule::ALL, "my-skill"));
    }

    #[test]
    fn a_skill_about_a_module_that_is_not_on_the_server_is_not_one() {
        assert_eq!(names(&[]), ["wrapt-context", "wrapt-writes"]);
        assert!(!is_reserved(&[], "campaigns-plan"));
        assert!(is_reserved(&[CompanyModule::Campaigns], "Campaigns-Plan"));
        assert_eq!(names(CompanyModule::ALL).len(), BUILT_INS.len());
    }
}
