//! The Threads service boundary. Every method authorizes its own caller and returns
//! [`crate::ThreadsError`]; missing and unreadable threads have the same `NotFound` result.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Version};

use crate::{
    AddContext, AddMember, ApprovalView, BlobContent, ContextRefView, ContinueOnRunner,
    ContinueOnRunnerResult, CountThreads, CreateThread, EventPage, FinishThread, HomeAgentAnswer,
    HomeAgentRequest, HomeInstallInput, HomeInstallOutcome, HomeInstallStatus, HomeMachine,
    HomeRemoveOutcome, HomeReservation, HostThreadOpen, LeftHome, LinkPr, ListThreads, MemberView,
    MessagePosted, PairedRunnerLink, PostMessage, PrLinkView, PresenceSignal, ReleaseFirstInput,
    RequestHandover, ResolveApproval, RunnerFollow, SwitchDriver, Thread, ThreadAgent,
    ThreadCounts, ThreadOptions, ThreadPage, ThreadPatch, ThreadsError,
};

/// The Threads service (plan AG6a D3, D9, D11, D16, D20). The `expected` arguments are the
/// `If-Match` versions; `None` skips the check for people and the HTTP layer demands it of agents.
#[wrapt_core::contract]
#[async_trait]
pub trait ThreadsService: Send + Sync {
    /// The confirmed paired runners and whether each can host Wrapt (OV4g2 plan D13): Wrapt's
    /// own reasons first, otherwise the machine's live answer (asked concurrently, nothing
    /// stored). Pending pairings are not listed. Administrator or system; read only.
    async fn home_machines(&self, cx: &Ctx) -> Result<Vec<HomeMachine>, ThreadsError>;
    /// Asks a paired machine to install Wrapt (OV4g2 plan D2, D8): refuses a fingerprint that is
    /// not the pairing's (`FingerprintMismatch`), a pairing that is not confirmed
    /// (`RunnerUnconfirmed`); opens TCP 443 in the cloud firewall of a DigitalOcean server Wrapt
    /// created; in one transaction under the pairing's lock reserves the machine as Wrapt's home
    /// and issues the signed install grant; sends it over the pairing's agent channel. A
    /// refusal by the machine is audited and returned as an outcome. Administrator or system.
    async fn home_install(
        &self,
        cx: &Ctx,
        input: HomeInstallInput,
    ) -> Result<HomeInstallOutcome, ThreadsError>;
    /// An install's status from the machine. Administrator or system.
    async fn home_install_status(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        grant: Uuid,
    ) -> Result<HomeInstallStatus, ThreadsError>;
    /// Asks the machine to remove the stack the install `install` created for the relocation
    /// server `server`, with a signed `remove` grant naming that server. `Removed` (the machine
    /// is done) clears the reservation made for `server` only and takes back the DigitalOcean
    /// rule that reservation added; `Pending` (the machine accepted and is not done) clears
    /// nothing. A pairing that has ended (`replaced` or `cancelled`) cannot be reached by a
    /// grant: the reservation is cleared locally, the rule is taken back only when no other
    /// pairing of the profile is reserved, `pending` or `confirmed`, and the answer is `Removed`
    /// (also when nothing was reserved for `server`). Administrator or system.
    async fn home_remove(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        install: Uuid,
    ) -> Result<HomeRemoveOutcome, ThreadsError>;
    /// Where a removal the machine accepted stands (the grant `home_remove` answered `Pending`
    /// with). `Removed` clears the reservation as `home_remove` does; `Refused` keeps it;
    /// `Pending` changes nothing. For an ended pairing it clears locally, as `home_remove`
    /// does. Administrator or system.
    async fn home_remove_status(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        server: Uuid,
        grant: Uuid,
    ) -> Result<HomeRemoveOutcome, ThreadsError>;
    /// Every pairing that holds a home reservation, of any state, ordered by id (OV4g3 plan D1).
    /// Administrator or system; no `enabled` check, because the reservations are in a move's
    /// dump whether the module is on or not.
    async fn home_reservations(&self, cx: &Ctx) -> Result<Vec<HomeReservation>, ThreadsError>;
    /// Clears exactly the listed (pairing, server) reservations in one transaction, whatever the
    /// pairing's state, auditing each cleared one as `threads.runner_home_left` (OV4g3 plan D2).
    /// Never touches a firewall. Returns how many were cleared. Administrator or system; no
    /// `enabled` check.
    async fn release_left_homes(&self, cx: &Ctx, homes: &[LeftHome]) -> Result<u32, ThreadsError>;
    /// For each pair whose pairing has ended, clears its reservation locally as `home_remove`
    /// does for an ended pairing; does nothing for a `pending` or `confirmed` pairing or one
    /// reserved for another server (OV4g3 plan D3). Returns how many were cleared.
    /// Administrator or system.
    async fn home_clear_ended(&self, cx: &Ctx, homes: &[LeftHome]) -> Result<u32, ThreadsError>;
    /// Whether this process holds a live agent channel for the pairing (OV4g2 plan D5): the
    /// driver of a paired server takes a row only where this is true. Never asks the machine.
    fn home_channel_here(&self, pairing: Uuid) -> bool;
    /// Whether the pairing's machine is connected to Wrapt through another process: a `confirmed`
    /// pairing whose `link_state` is `connected` and whose agent channel is not in this process
    /// (OV4g4 plan D2). False for every other pairing; `NotFound` for an unknown one.
    /// Administrator or system, agents refused.
    async fn home_link_elsewhere(&self, cx: &Ctx, pairing: Uuid) -> Result<bool, ThreadsError>;
    /// How many confirmed paired runners there are, of any kind and state (the Move page's cheap
    /// check that a paired machine exists; it never asks a machine). Administrator or system.
    async fn home_machine_count(&self, cx: &Ctx) -> Result<usize, ThreadsError>;
    /// Sends one request over the pairing's agent channel in this process. `MachineUnreachable`
    /// when this process holds no live channel for the pairing or the request fails in
    /// transport. Administrator or system.
    async fn home_agent_request(
        &self,
        cx: &Ctx,
        pairing: Uuid,
        request: HomeAgentRequest,
    ) -> Result<HomeAgentAnswer, ThreadsError>;
    /// Suspends every live thread for a move of the instance (OV4f, plan D2 step 4): sandboxes
    /// torn down, grants revoked, status `suspended` with reason `moving`. Returns how many
    /// threads changed. Administrator with a recent sign-in; the threads stay suspended when the
    /// move is cancelled and their owners resume them.
    async fn stop_all_for_move(&self, cx: &Ctx) -> Result<u32, ThreadsError>;
    /// How many sandboxes a runner that is polling still has to settle (OV4g5 D6, the freeze's
    /// barrier): the sandbox's runner profile has a live lease and its state shows work in flight
    /// or still to do. Administrator; refused to agents.
    async fn sandboxes_settling_for_move(&self, cx: &Ctx) -> Result<u32, ThreadsError>;
    /// The threads that are not over and run, or asked to run, on a `host`-kind runner profile
    /// (OV4f plan D13), oldest first. Administrator.
    async fn host_threads_open(&self, cx: &Ctx) -> Result<Vec<HostThreadOpen>, ThreadsError>;
    /// The confirmed paired runners and the direction each is linked in (OV4g plan D5): the
    /// move's checks tell whether they can follow. Administrator; read only.
    async fn paired_runner_links(&self, cx: &Ctx) -> Result<Vec<PairedRunnerLink>, ThreadsError>;
    /// The confirmed paired runners that dial Wrapt and have no address Wrapt could dial: they
    /// cannot follow a move to a computer (OV4g plan D8). Administrator; read only.
    async fn runners_without_address(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<PairedRunnerLink>, ThreadsError>;
    /// The confirmed paired runners with where each stands after a move (OV4g plan D6):
    /// connected, waiting, unreachable or needing a relay. Administrator; read only.
    async fn runner_follow(&self, cx: &Ctx) -> Result<Vec<RunnerFollow>, ThreadsError>;
    /// Ends the threads with these keys for a move (OV4f plan D13): the finish path with the
    /// workspace forced, so nothing waits on a dirty worktree. A thread that is already over is
    /// left alone. Returns how many ended. Administrator; no step-up (the route that started the
    /// move checked it).
    async fn end_threads_for_move(&self, cx: &Ctx, keys: &[String]) -> Result<u32, ThreadsError>;
    /// What a restored copy does before it serves (OV4f plan D6 step 9): `threads.local_runner`
    /// is switched off (the managed runner belongs to the old computer) and every `host`-kind
    /// runner profile is disabled (a worktree on the old computer is not on this one). Returns
    /// how many profiles it disabled. Administrator or system; no step-up.
    async fn after_move_restore(&self, cx: &Ctx) -> Result<u32, ThreadsError>;
    /// What the start dialog needs.
    async fn options(&self, cx: &Ctx) -> Result<ThreadOptions, ThreadsError>;
    /// Asks `agent` again which models it has on this computer, when a person opens the model menu
    /// (OS5d-1 D2). It never waits: [`options`](Self::options) says how the check stands. OpenCode
    /// only; at most one check runs, and none starts within ten seconds of the last attempt.
    async fn check_agent(&self, cx: &Ctx, agent: ThreadAgent) -> Result<(), ThreadsError>;
    /// The runners the caller may name and the defaults that apply (humans only, OV4e).
    async fn runner_choices(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<crate::RunnerChoices, ThreadsError>;
    /// Branch names for the composer's *Branch from* picker (threads-composer TC3): each
    /// repository's base branch in the project, and the branches of the project's threads the
    /// caller can read, filtered by `q`. Needs the caller's read of the project.
    async fn branches(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        q: Option<&str>,
    ) -> Result<crate::ThreadBranches, ThreadsError>;
    /// Starts a thread and admits it, or queues it when there is no capacity.
    async fn create(&self, cx: &Ctx, input: CreateThread) -> Result<Thread, ThreadsError>;
    /// Reads a thread the caller can see.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Thread, ThreadsError>;
    /// Lists the threads the caller can see, newest first.
    async fn list(&self, cx: &Ctx, query: ListThreads) -> Result<ThreadPage, ThreadsError>;
    /// Counts the visible threads by group, by agent and the caller's own; the filters narrow
    /// like the list's.
    async fn counts(&self, cx: &Ctx, query: CountThreads) -> Result<ThreadCounts, ThreadsError>;
    /// Changes title, autonomy, keep-awake, open web, privacy and source toggles.
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: ThreadPatch,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError>;
    /// Suspends a thread: the sandbox is detached and its seat released.
    async fn suspend(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError>;
    /// Resumes a suspended thread, or queues it when there is no capacity.
    async fn resume(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError>;
    /// Finishes a thread with an optional result line (`409` while the workspace is dirty).
    async fn finish(
        &self,
        cx: &Ctx,
        key: &str,
        input: FinishThread,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError>;
    /// Continues a thread that waits for its runner on another runner (OV4e): moves it when it
    /// has not started, else starts a new thread from its work branch (owner only, humans only).
    async fn continue_on_runner(
        &self,
        cx: &Ctx,
        key: &str,
        input: ContinueOnRunner,
        expected: Option<Version>,
    ) -> Result<ContinueOnRunnerResult, ThreadsError>;
    /// Retries a failed thread: same key, new attempt.
    async fn retry(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError>;
    /// Stops a thread at once (the owner's or an administrator's kill switch).
    async fn stop(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Thread, ThreadsError>;
    /// The members of a thread.
    async fn members(&self, cx: &Ctx, key: &str) -> Result<Vec<MemberView>, ThreadsError>;
    /// Adds a collaborator or viewer; returns the members.
    async fn add_member(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddMember,
    ) -> Result<Vec<MemberView>, ThreadsError>;
    /// Removes a collaborator or viewer.
    async fn remove_member(&self, cx: &Ctx, key: &str, user: UserId) -> Result<(), ThreadsError>;
    /// The context refs of a thread.
    async fn context(&self, cx: &Ctx, key: &str) -> Result<Vec<ContextRefView>, ThreadsError>;
    /// Attaches an entity the caller can read.
    async fn add_context(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddContext,
    ) -> Result<ContextRefView, ThreadsError>;
    /// Detaches an entity. A restriction it caused is not lifted.
    async fn remove_context(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<(), ThreadsError>;
    /// The pull requests linked to the thread (members read).
    async fn prs(&self, cx: &Ctx, key: &str) -> Result<Vec<PrLinkView>, ThreadsError>;
    /// Links a pull request (owner, collaborator or administrator). Linking the same repository
    /// and number again returns the stored link and changes nothing.
    async fn link_pr(&self, cx: &Ctx, key: &str, input: LinkPr)
    -> Result<PrLinkView, ThreadsError>;
    /// Proposes a handover to another person (owner or administrator).
    async fn request_handover(
        &self,
        cx: &Ctx,
        key: &str,
        input: RequestHandover,
    ) -> Result<Thread, ThreadsError>;
    /// The proposed owner accepts.
    async fn accept_handover(&self, cx: &Ctx, key: &str) -> Result<Thread, ThreadsError>;
    /// The proposed owner declines (the owner may withdraw the request the same way).
    async fn decline_handover(&self, cx: &Ctx, key: &str) -> Result<Thread, ThreadsError>;
    /// The chat events with `seq >= from`, oldest first (`limit` 1 to 500, default 100).
    async fn events(
        &self,
        cx: &Ctx,
        key: &str,
        from: u64,
        limit: Option<u16>,
    ) -> Result<EventPage, ThreadsError>;
    /// The events of one subagent (TC7), from `from`, oldest first: what it produced
    /// (`parent` = `id`) and the two events of the call that started and ended it. Same
    /// visibility, ACL and paging as [`ThreadsService::events`]; an unknown `id` is an empty page.
    async fn subagent_events(
        &self,
        cx: &Ctx,
        key: &str,
        id: &str,
        from: u64,
        limit: Option<u16>,
    ) -> Result<EventPage, ThreadsError>;
    /// A large event field. `NotFound` for a blob of another thread.
    async fn blob(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<BlobContent, ThreadsError>;
    /// Stores the person's message at once and queues it for the agent.
    async fn post_message(
        &self,
        cx: &Ctx,
        key: &str,
        input: PostMessage,
    ) -> Result<MessagePosted, ThreadsError>;
    /// Sends the message with this `seq` again, which may not have reached the agent
    /// (`message.undelivered`), and resumes a suspended thread (owner, collaborator). `Conflict`
    /// when the message is on its way, arrived or was sent again; `NotFound` for no such message.
    async fn resend_message(
        &self,
        cx: &Ctx,
        key: &str,
        seq: u64,
    ) -> Result<MessagePosted, ThreadsError>;
    /// Releases the first message of a thread created with `hold_first_input`, with its
    /// attachments (owner, collaborator). `Conflict` when no draft is held.
    async fn first_input(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReleaseFirstInput,
    ) -> Result<MessagePosted, ThreadsError>;
    /// Stops the agent's current turn (owner, collaborator).
    async fn interrupt(&self, cx: &Ctx, key: &str) -> Result<(), ThreadsError>;
    /// Asks threadd to hand the session to the chat driver or the console.
    async fn switch_driver(
        &self,
        cx: &Ctx,
        key: &str,
        input: SwitchDriver,
    ) -> Result<(), ThreadsError>;
    /// Records that the caller is at the keyboard (`thread_member.last_input_at`). Members only.
    async fn presence(
        &self,
        cx: &Ctx,
        key: &str,
        signal: PresenceSignal,
    ) -> Result<(), ThreadsError>;
    /// The approvals of a thread, newest first.
    async fn approvals(&self, cx: &Ctx, key: &str) -> Result<Vec<ApprovalView>, ThreadsError>;
    /// Decides an approval (owner and collaborators).
    async fn resolve_approval(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: ResolveApproval,
    ) -> Result<ApprovalView, ThreadsError>;
}
