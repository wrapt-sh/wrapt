//! What the Start page offers on this computer (OV3, D3): the platform, the words for it, and
//! which cards are shown and in what state. Pure: the shell reads the facts.

use serde::Serialize;

use crate::runnermode::Availability;

/// The computer the app runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Mac,
    Linux,
    Windows,
}

impl Platform {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    /// What the pages call this computer.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Mac => "this Mac",
            Self::Linux => "this computer",
            Self::Windows => "this PC",
        }
    }
}

/// The first card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalCard {
    /// "Set up a new Wrapt on this Mac".
    SetUp,
    /// "Open Wrapt on this Mac": one exists.
    Open,
    /// Windows: shown, disabled, with its own text.
    WindowsOff,
    /// This build has no server to run: shown, disabled.
    Unavailable,
}

/// What the shell knows about the local Wrapt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFacts {
    /// A local server can run in this build and on this computer.
    pub available: bool,
    /// Its record exists.
    pub record: bool,
    /// The id of the local entry, when there is one.
    pub entry_id: Option<String>,
    /// `starting`, `running`, `stopped` or `failed`.
    pub state: &'static str,
}

/// What the shell knows about the runner of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerFacts {
    /// A runner is set up here (a Mac: the VM exists; Linux: the installer's unit exists).
    pub exists: bool,
    /// `preparing`, `pair`, `pending`, `paired` or `stopped`, when it is known.
    pub state: Option<&'static str>,
    pub availability: Availability,
}

impl RunnerFacts {
    /// No runner, and nothing known about whether one can start.
    pub const NONE: Self = Self {
        exists: false,
        state: None,
        availability: Availability::Unavailable,
    };
}

/// What `start_options` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartOptions {
    pub platform: Platform,
    pub word: &'static str,
    pub local_card: LocalCard,
    /// The local Wrapt's state, when it exists.
    pub local_state: Option<&'static str>,
    /// The local entry to open, when there is one (without it, the Start choice runs).
    pub local_id: Option<String>,
    /// The runner card is shown (never on Windows).
    pub runner_shown: bool,
    /// A runner is set up here: the third card becomes "Runner on this Mac" with its state.
    pub runner_exists: bool,
    /// The runner's state for that card's pill.
    pub runner_state: Option<&'static str>,
    /// Whether the runner mode can start here (the runner page says why when it cannot).
    pub runner_availability: Availability,
}

#[must_use]
pub fn options(platform: Platform, facts: &LocalFacts, runner: &RunnerFacts) -> StartOptions {
    let exists = facts.record || facts.entry_id.is_some();
    let local_card = if platform == Platform::Windows {
        LocalCard::WindowsOff
    } else if !facts.available {
        LocalCard::Unavailable
    } else if exists {
        LocalCard::Open
    } else {
        LocalCard::SetUp
    };
    let shows_state = local_card == LocalCard::Open;
    StartOptions {
        platform,
        word: platform.word(),
        local_card,
        local_state: shows_state.then_some(facts.state),
        local_id: shows_state.then(|| facts.entry_id.clone()).flatten(),
        runner_shown: platform != Platform::Windows,
        runner_exists: platform != Platform::Windows && runner.exists,
        runner_state: (platform != Platform::Windows && runner.exists)
            .then_some(runner.state)
            .flatten(),
        runner_availability: if platform == Platform::Windows {
            Availability::Windows
        } else {
            runner.availability
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn facts() -> LocalFacts {
        LocalFacts {
            available: true,
            record: false,
            entry_id: None,
            state: "stopped",
        }
    }

    #[test]
    fn the_words_for_this_computer() {
        assert_eq!(Platform::Mac.word(), "this Mac");
        assert_eq!(Platform::Linux.word(), "this computer");
        assert_eq!(Platform::Windows.word(), "this PC");
        let json =
            serde_json::to_value(options(Platform::Mac, &facts(), &RunnerFacts::NONE)).unwrap();
        assert_eq!(json["platform"], "mac");
        assert_eq!(json["word"], "this Mac");
        assert_eq!(json["local_card"], "set_up");
        let json =
            serde_json::to_value(options(Platform::Windows, &facts(), &RunnerFacts::NONE)).unwrap();
        assert_eq!(json["platform"], "windows");
        assert_eq!(json["local_card"], "windows_off");
    }

    #[test]
    fn a_mac_and_linux_offer_set_up_and_the_runner() {
        for platform in [Platform::Mac, Platform::Linux] {
            let o = options(platform, &facts(), &RunnerFacts::NONE);
            assert_eq!(o.local_card, LocalCard::SetUp);
            assert!(o.runner_shown);
            assert!(!o.runner_exists);
            assert_eq!(o.local_state, None);
            assert_eq!(o.local_id, None);
        }
    }

    #[test]
    fn windows_has_card_one_off_and_no_runner() {
        let o = options(Platform::Windows, &facts(), &RunnerFacts::NONE);
        assert_eq!(o.local_card, LocalCard::WindowsOff);
        assert!(!o.runner_shown);
        // Even with a record or an entry (a copied data folder): nothing runs here.
        let mut f = facts();
        f.available = false;
        f.record = true;
        f.entry_id = Some("id".into());
        assert_eq!(
            options(Platform::Windows, &f, &RunnerFacts::NONE).local_card,
            LocalCard::WindowsOff
        );
    }

    #[test]
    fn a_local_wrapt_turns_card_one_into_open_with_its_state() {
        let mut f = facts();
        f.record = true;
        f.state = "running";
        let o = options(Platform::Mac, &f, &RunnerFacts::NONE);
        assert_eq!(o.local_card, LocalCard::Open);
        assert_eq!(o.local_state, Some("running"));
        assert_eq!(
            o.local_id, None,
            "the record alone: the Start choice brings the entry back"
        );
        f.entry_id = Some("0190a1b2".into());
        let o = options(Platform::Linux, &f, &RunnerFacts::NONE);
        assert_eq!(o.local_card, LocalCard::Open);
        assert_eq!(o.local_id.as_deref(), Some("0190a1b2"));
        // An entry with no record still exists.
        let mut f = facts();
        f.entry_id = Some("x".into());
        f.state = "starting";
        let o = options(Platform::Mac, &f, &RunnerFacts::NONE);
        assert_eq!(o.local_card, LocalCard::Open);
        assert_eq!(o.local_state, Some("starting"));
    }

    #[test]
    fn no_bundled_server_is_not_available_in_this_build() {
        let mut f = facts();
        f.available = false;
        for platform in [Platform::Mac, Platform::Linux] {
            let o = options(platform, &f, &RunnerFacts::NONE);
            assert_eq!(o.local_card, LocalCard::Unavailable);
            // The runner card does not depend on the server.
            assert!(o.runner_shown);
        }
        f.record = true;
        assert_eq!(
            options(Platform::Mac, &f, &RunnerFacts::NONE).local_card,
            LocalCard::Unavailable
        );
    }

    #[test]
    fn an_existing_runner_turns_card_three_into_its_state() {
        let ready = RunnerFacts {
            exists: true,
            state: Some("paired"),
            availability: Availability::Ready,
        };
        for platform in [Platform::Mac, Platform::Linux] {
            let o = options(platform, &facts(), &ready);
            assert!(o.runner_exists);
            assert_eq!(o.runner_state, Some("paired"));
            assert_eq!(o.runner_availability, Availability::Ready);
        }
        // Windows never has one, whatever was read.
        let o = options(Platform::Windows, &facts(), &ready);
        assert!(!o.runner_exists && o.runner_state.is_none());
        assert_eq!(o.runner_availability, Availability::Windows);
        // The state of a runner that does not exist is not shown.
        let none = RunnerFacts {
            exists: false,
            state: Some("paired"),
            availability: Availability::NoLima,
        };
        let o = options(Platform::Mac, &facts(), &none);
        assert!(!o.runner_exists && o.runner_state.is_none());
        assert_eq!(o.runner_availability, Availability::NoLima);
    }
}
