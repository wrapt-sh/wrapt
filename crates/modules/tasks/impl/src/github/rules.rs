//! The status rules R1 to R4 (ADR-0035 Decision 5, plan D5) as a pure function of plain data.
//!
//! Automation only moves a task forward along backlog < todo < in_progress < in_review < done,
//! from the statuses each rule lists, never from done, canceled or suggested, and only through
//! a closing link. R4 never moves a task; it can only ask for a notice.

use wrapt_tasks_api::TaskStatus;

use super::settings::GithubSettings;

/// A rule, named by its switch in the `tasks.github` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rule {
    /// R1: work started.
    Started,
    /// R2: in review.
    InReview,
    /// R3: merged into a done branch.
    Done,
    /// R4: closed without merge.
    ClosedUnmerged,
}

impl Rule {
    /// The name used in the setting and in event causes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::InReview => "in_review",
            Self::Done => "done",
            Self::ClosedUnmerged => "closed_unmerged",
        }
    }
}

/// What caused a decision, as the `cause.event` of a status change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CauseEvent {
    /// A branch with the key was created.
    BranchCreated,
    /// A pull request was opened.
    Opened,
    /// A draft pull request became ready.
    ReadyForReview,
    /// A review was requested.
    ReviewRequested,
    /// A pull request was merged.
    Merged,
    /// A person or agent linked the pull request.
    Linked,
    /// A later item showed a transition that was missed.
    Reconciled,
}

impl CauseEvent {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BranchCreated => "branch_created",
            Self::Opened => "opened",
            Self::ReadyForReview => "ready_for_review",
            Self::ReviewRequested => "review_requested",
            Self::Merged => "merged",
            Self::Linked => "linked",
            Self::Reconciled => "reconciled",
        }
    }
}

/// The state of a pull request as the code link stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    /// Open as a draft.
    Draft,
    /// Open and ready.
    Open,
    /// Merged.
    Merged,
    /// Closed without merge.
    Closed,
}

impl PrState {
    /// Reads a `tasks.code_link.state` value of a pull request.
    #[must_use]
    pub fn parse(state: &str) -> Option<Self> {
        match state {
            "draft" => Some(Self::Draft),
            "open" => Some(Self::Open),
            "merged" => Some(Self::Merged),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }

    const fn is_live(self) -> bool {
        matches!(self, Self::Draft | Self::Open)
    }
}

/// The webhook action of a pull-request item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrAction {
    /// `opened`.
    Opened,
    /// `ready_for_review`.
    ReadyForReview,
    /// `review_requested`.
    ReviewRequested,
    /// `closed`, merged or not (the state says which).
    Closed,
    /// Any other action (`synchronize`, `edited`, `converted_to_draft`, `reopened`, `labeled`,
    /// a reconcile item, ...): it updates the link and triggers nothing by itself.
    Other,
}

/// What happened, for one closing link of one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger<'a> {
    /// A webhook branch `created` with the key.
    BranchCreated,
    /// A pull-request item. `state` is the re-fetched state (the provider is the truth);
    /// `stored` is the state this link had before the item, `None` for a link first seen now.
    PullRequest {
        /// The webhook action.
        action: PrAction,
        /// The re-fetched state.
        state: PrState,
        /// The state stored before, if the link existed.
        stored: Option<PrState>,
        /// The branch the pull request merges into.
        base_ref: &'a str,
    },
    /// A manual link (REST, agent, Threads) with the PR's current state.
    ManualLink {
        /// The state read from GitHub.
        state: PrState,
        /// The branch the pull request merges into.
        base_ref: &'a str,
    },
    /// Backfill items and links first seen by `reconcile`: link only, no rule.
    Backfill,
}

/// The facts of one decision.
#[derive(Debug, Clone, Copy)]
pub struct Input<'a> {
    /// The admin setting.
    pub settings: &'a GithubSettings,
    /// The repository, `owner/name`.
    pub repo: &'a str,
    /// The repository's default branch (the done branch when none is configured).
    pub default_branch: &'a str,
    /// The task's current status.
    pub status: TaskStatus,
    /// Whether this link is closing. Non-closing links never trigger.
    pub closing: bool,
    /// Whether another closing, non-removed pull-request link on the task is draft or open.
    pub other_open_closing: bool,
    /// What happened.
    pub trigger: Trigger<'a>,
}

/// The outcome for one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Move the task forward.
    Move {
        /// The target status.
        to: TaskStatus,
        /// The rule that decided it.
        rule: Rule,
        /// What caused it.
        event: CauseEvent,
    },
    /// R4: the pull request was closed unmerged and the task is in review with no other open
    /// closing pull request. The task does not move; the caller raises the notice.
    ClosedUnmergedNotice,
    /// No rule applies.
    Nothing,
}

/// What a trigger asks for before status and switches are considered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Started(CauseEvent),
    InReview(CauseEvent),
    Done(CauseEvent),
    ClosedUnmerged,
    Nothing,
}

fn want(trigger: Trigger<'_>) -> (Want, Option<&str>) {
    match trigger {
        Trigger::BranchCreated => (Want::Started(CauseEvent::BranchCreated), None),
        Trigger::Backfill => (Want::Nothing, None),
        Trigger::ManualLink { state, base_ref } => (
            match state {
                PrState::Draft => Want::Started(CauseEvent::Linked),
                PrState::Open => Want::InReview(CauseEvent::Linked),
                PrState::Merged => Want::Done(CauseEvent::Linked),
                PrState::Closed => Want::Nothing,
            },
            Some(base_ref),
        ),
        Trigger::PullRequest {
            action,
            state,
            stored,
            base_ref,
        } => {
            let by_action = match (action, state) {
                (PrAction::Opened, PrState::Draft) => Want::Started(CauseEvent::Opened),
                (PrAction::Opened, PrState::Open) => Want::InReview(CauseEvent::Opened),
                (PrAction::ReadyForReview, PrState::Open) => {
                    Want::InReview(CauseEvent::ReadyForReview)
                }
                (PrAction::ReviewRequested, PrState::Open) => {
                    Want::InReview(CauseEvent::ReviewRequested)
                }
                // Provider as truth: a late delivery for a PR that is already finished.
                (
                    PrAction::Opened
                    | PrAction::ReadyForReview
                    | PrAction::ReviewRequested
                    | PrAction::Closed,
                    PrState::Merged,
                ) => Want::Done(CauseEvent::Merged),
                (
                    PrAction::Opened
                    | PrAction::ReadyForReview
                    | PrAction::ReviewRequested
                    | PrAction::Closed,
                    PrState::Closed,
                ) => Want::ClosedUnmerged,
                _ => Want::Nothing,
            };
            let wanted = if by_action == Want::Nothing {
                missed(stored, state)
            } else {
                by_action
            };
            (wanted, Some(base_ref))
        }
    }
}

/// A transition the stored state shows was missed: a live link now merged, closed, or a draft
/// now open.
fn missed(stored: Option<PrState>, state: PrState) -> Want {
    match (stored, state) {
        (Some(from), PrState::Merged) if from.is_live() => Want::Done(CauseEvent::Reconciled),
        (Some(from), PrState::Closed) if from.is_live() => Want::ClosedUnmerged,
        (Some(PrState::Draft), PrState::Open) => Want::InReview(CauseEvent::Reconciled),
        _ => Want::Nothing,
    }
}

const fn from_started(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Backlog | TaskStatus::Todo)
}

const fn from_in_review(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Backlog | TaskStatus::Todo | TaskStatus::InProgress
    )
}

const fn from_done(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Backlog | TaskStatus::Todo | TaskStatus::InProgress | TaskStatus::InReview
    )
}

/// Decides what one item does to one task through one link.
#[must_use]
pub fn decide(input: &Input<'_>) -> Decision {
    if !input.closing {
        return Decision::Nothing;
    }
    let (wanted, base_ref) = want(input.trigger);
    let on = |rule| input.settings.rule_enabled(rule, input.repo);
    match wanted {
        Want::Started(event) if on(Rule::Started) && from_started(input.status) => Decision::Move {
            to: TaskStatus::InProgress,
            rule: Rule::Started,
            event,
        },
        Want::InReview(event) if on(Rule::InReview) && from_in_review(input.status) => {
            Decision::Move {
                to: TaskStatus::InReview,
                rule: Rule::InReview,
                event,
            }
        }
        Want::Done(event)
            if on(Rule::Done)
                && from_done(input.status)
                && !input.other_open_closing
                && base_ref.is_some_and(|base| {
                    input
                        .settings
                        .done_branch_matches(input.repo, input.default_branch, base)
                }) =>
        {
            Decision::Move {
                to: TaskStatus::Done,
                rule: Rule::Done,
                event,
            }
        }
        Want::ClosedUnmerged
            if on(Rule::ClosedUnmerged)
                && input.status == TaskStatus::InReview
                && !input.other_open_closing =>
        {
            Decision::ClosedUnmergedNotice
        }
        _ => Decision::Nothing,
    }
}
