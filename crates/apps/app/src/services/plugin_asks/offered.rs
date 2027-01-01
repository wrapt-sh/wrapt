//! What may be asked at all. A contract grows, and a new method must not be open to plugins
//! because of that: it is refused until somebody adds it here and thinks about what it gives away.

use wrapt_files_api::RemoteFilesService;
use wrapt_graph::RemoteRecords;
use wrapt_identity::RemotePeople;
use wrapt_integrations_api::domain::RemoteGithubApi;
use wrapt_projects_api::RemoteProjectDirectory;
use wrapt_shell_api::{
    RemoteInboxService, RemoteProposalService, RemoteSavedViewReader, RemoteTimeZones,
};

/// What the administrator must have accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Needs {
    /// A scope in `permissions.scopes`. `x:write` includes `x:read`.
    Scope(&'static str),
    /// The key of a setting of the plugin's own, in `permissions.settings`. Checked with the call.
    OwnSetting,
}

/// One method that plugins may call, at `/_core/v0/<contract>/<method>`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Offered {
    pub contract: &'static str,
    pub method: &'static str,
    pub needs: Needs,
    /// Answering it can mean that Wrapt asks the plugin something in turn.
    pub asks_back: bool,
    /// It would be done again when it is asked again, because its answer got lost. So it takes a
    /// key, and the same key does it once.
    ///
    /// The other calls that change something need none: a proposal has a key in its draft, which
    /// is kept with it, an event puts items into Inboxes once, and an item that is resolved or a
    /// setting that is written stays so when it is done again.
    pub takes_key: bool,
}

const fn read(contract: &'static str, method: &'static str, scope: &'static str) -> Offered {
    Offered {
        contract,
        method,
        needs: Needs::Scope(scope),
        asks_back: false,
        takes_key: false,
    }
}

const fn submit(contract: &'static str, method: &'static str, scope: &'static str) -> Offered {
    Offered {
        asks_back: true,
        ..read(contract, method, scope)
    }
}

const PEOPLE: &str = RemotePeople::CONTRACT;
const PROJECTS: &str = RemoteProjectDirectory::CONTRACT;
const GITHUB: &str = RemoteGithubApi::CONTRACT;
const PROPOSALS: &str = RemoteProposalService::CONTRACT;
const INBOX: &str = RemoteInboxService::CONTRACT;

/// The two calls that belong to no trait.
pub(super) const RIGHTS: (&str, &str) = (PEOPLE, "rights");
pub(super) const WRITE_SETTING: (&str, &str) = ("settings", "write");

pub(super) const OFFERED: &[Offered] = &[
    read(PEOPLE, "person", "people:read"),
    read(PEOPLE, "by_handle", "people:read"),
    read(PEOPLE, "names", "people:read"),
    read(RIGHTS.0, RIGHTS.1, "people:read"),
    read(RemoteTimeZones::CONTRACT, "time_zone", "people:read"),
    read(PROJECTS, "find", "projects:read"),
    read(PROJECTS, "find_many", "projects:read"),
    read(PROJECTS, "memberships", "projects:read"),
    read(PROJECTS, "is_project_admin", "projects:read"),
    read(RemoteFilesService::CONTRACT, "list_for_owner", "files:read"),
    read(GITHUB, "pull_request", "github:read"),
    read(GITHUB, "users_by_login", "github:read"),
    read(GITHUB, "logins_of", "github:read"),
    read(GITHUB, "check_suites", "github:read"),
    read(RemoteSavedViewReader::CONTRACT, "read", "views:read"),
    read(RemoteRecords::CONTRACT, "resolve", "links:read"),
    submit(PROPOSALS, "submit", "review:write"),
    submit(PROPOSALS, "gate", "review:write"),
    read(PROPOSALS, "get", "review:read"),
    read(INBOX, "on_event", "inbox:write"),
    Offered {
        takes_key: true,
        ..read(INBOX, "raise", "inbox:write")
    },
    read(INBOX, "resolve", "inbox:write"),
    Offered {
        contract: WRITE_SETTING.0,
        method: WRITE_SETTING.1,
        needs: Needs::OwnSetting,
        asks_back: false,
        takes_key: false,
    },
];

/// The contracts of plugins that are part of this server, for a plugin whose manifest uses them:
/// the version and the methods.
pub(super) const BUILT_IN: &[(&str, u32, &[&str])] = &[
    #[cfg(feature = "bundled-plugins")]
    (
        wrapt_directory_api::RemoteDirectoryReads::CONTRACT,
        1,
        &["merge_undone", "merges_since", "unmerges_since"],
    ),
];

pub(super) fn find(contract: &str, method: &str) -> Option<&'static Offered> {
    OFFERED
        .iter()
        .find(|o| o.contract == contract && o.method == method)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_offered_exists_and_is_there_once() {
        let known: &[(&str, &[&str])] = &[
            (PEOPLE, RemotePeople::METHODS),
            (RemoteTimeZones::CONTRACT, RemoteTimeZones::METHODS),
            (PROJECTS, RemoteProjectDirectory::METHODS),
            (RemoteFilesService::CONTRACT, RemoteFilesService::METHODS),
            (GITHUB, RemoteGithubApi::METHODS),
            (
                RemoteSavedViewReader::CONTRACT,
                RemoteSavedViewReader::METHODS,
            ),
            (RemoteRecords::CONTRACT, RemoteRecords::METHODS),
            (PROPOSALS, RemoteProposalService::METHODS),
            (INBOX, RemoteInboxService::METHODS),
            (RIGHTS.0, &[RIGHTS.1]),
            (WRITE_SETTING.0, &[WRITE_SETTING.1]),
            #[cfg(feature = "bundled-plugins")]
            (
                wrapt_directory_api::RemoteDirectoryReads::CONTRACT,
                wrapt_directory_api::RemoteDirectoryReads::METHODS,
            ),
        ];
        let mut all: Vec<(&str, &str)> = OFFERED.iter().map(|o| (o.contract, o.method)).collect();
        for (contract, _, methods) in BUILT_IN {
            all.extend(methods.iter().map(|m| (*contract, *m)));
        }
        for (contract, method) in &all {
            assert!(
                known
                    .iter()
                    .any(|(c, methods)| c == contract && methods.contains(method)),
                "{contract}/{method} does not exist"
            );
        }
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
    }
}
