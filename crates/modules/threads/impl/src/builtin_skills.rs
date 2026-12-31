//! The skills that ship in the thread image (ADR-0094 decision 4), listed read-only next to the
//! library. The table is code, not a read of the machine; a test keeps the Wrapt rows equal to
//! `sdks/agent-plugin/skills/`. Library names equal to one of these are refused. The skill of a
//! plugin is not one of them: it comes with the plugin.

use wrapt_threads_api::{BuiltInOrigin, SkillSource, SkillSummary};

/// One image skill.
pub(crate) struct BuiltIn {
    pub(crate) name: &'static str,
    pub(crate) description: &'static str,
    pub(crate) origin: BuiltInOrigin,
}

/// The image skills of the Wrapt plugin.
pub(crate) const BUILT_INS: &[BuiltIn] = &[
    BuiltIn {
        name: "wrapt-context",
        description: "Use to get company context from Wrapt before guessing. Search first, resolve refs such as TH-14, follow links, and cite the refs you used. Also use when a request mentions a ref, or when you need to know what the company already decided or wrote down.",
        origin: BuiltInOrigin::Wrapt,
    },
    BuiltIn {
        name: "wrapt-writes",
        description: "Use before changing anything in Wrapt through a write tool. Covers applied versus proposed changes, the required idempotency key, giving a reason and a confidence, retries, and what to do when a change is refused. Read it whenever a Wrapt tool that creates or updates something appears in your tool list.",
        origin: BuiltInOrigin::Wrapt,
    },
];

/// Whether `name` (any case) is an image skill.
pub(crate) fn is_reserved(name: &str) -> bool {
    BUILT_INS.iter().any(|b| b.name.eq_ignore_ascii_case(name))
}

/// The names of the image skills, for the plugins service: a content plugin's skill with one of
/// these names is dropped (the core wins).
#[must_use]
pub fn names() -> Vec<String> {
    BUILT_INS.iter().map(|b| b.name.to_owned()).collect()
}

/// The image skills as list rows.
pub(crate) fn summaries() -> Vec<SkillSummary> {
    BUILT_INS
        .iter()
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
    use crate::grants::CompanyModule;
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

    /// What a plugin adds is in folders called `plugins` of `sdks/agent-plugin`, which no image
    /// gets. So a skill neither names a tool of a plugin nor sends the agent to such a folder.
    #[test]
    fn the_skills_name_no_tool_of_a_plugin_and_no_folder_that_is_not_there() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../sdks/agent-plugin/skills");
        for b in BUILT_INS {
            let md = std::fs::read_to_string(dir.join(b.name).join("SKILL.md")).unwrap();
            assert!(!md.contains("plugins/"), "{}", b.name);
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
        assert!(is_reserved("Wrapt-Writes"));
        assert!(!is_reserved("my-skill"));
    }

    /// The core wins over a plugin's skill with the same name, so a plugin's own must not be here.
    #[test]
    fn the_skill_of_a_plugin_is_not_built_in() {
        assert_eq!(names(), ["wrapt-context", "wrapt-writes"]);
        assert!(!is_reserved("campaigns-plan"));
    }
}
