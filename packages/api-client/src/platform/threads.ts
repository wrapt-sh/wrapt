/*
 * The Threads DTOs (AG6b Group H), the way `tasks.ts` does it: every REST type is the generated
 * OpenAPI schema (`components['schemas']`); nothing is mirrored by hand except the event payloads
 * below. They live in this package, not in the module, because the MSW mocks and the tests read
 * them and may not import `src/modules/**` (dependency rule shell-not-into-modules). The server always writes an `Option` field (as `null`),
 * but OpenAPI marks it optional, so the screens read `field ?? null`.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type AcceptPooled = Schemas['AcceptPooled'];
export type AddContext = Schemas['AddContext'];
export type AddMember = Schemas['AddMember'];
export type AgentOption = Schemas['AgentOption'];
export type Autonomy = Schemas['Autonomy'];
export type BucketProvider = Schemas['BucketProvider'];
export type BucketSharing = Schemas['BucketSharing'];
export type BucketStatus = Schemas['BucketStatus'];
export type BucketView = Schemas['BucketView'];
export type Effort = Schemas['Effort'];
export type CapacityPreview = Schemas['CapacityPreview'];
export type ContextRefView = Schemas['ContextRefView'];
export type ContextUsage = Schemas['ContextUsage'];
export type CreateBucket = Schemas['CreateBucket'];
export type CreateThread = Schemas['CreateThread'];
export type CredentialType = Schemas['CredentialType'];
export type CredentialView = Schemas['CredentialView'];
export type DriverMode = Schemas['DriverMode'];
export type EntityChip = Schemas['EntityChip'];
export type FailureClass = Schemas['FailureClass'];
export type FailureInfo = Schemas['FailureInfo'];
export type FinishThread = Schemas['FinishThread'];
export type GitFileChange = Schemas['GitFileChange'];
export type GitFileStatus = Schemas['GitFileStatus'];
export type GitRepoStatus = Schemas['GitRepoStatus'];
export type HandoverPhase = Schemas['HandoverPhase'];
export type HandoverView = Schemas['HandoverView'];
export type ImageChannel = Schemas['ImageChannel'];
export type MachineView = Schemas['MachineView'];
export type MemberRole = Schemas['MemberRole'];
export type MemberView = Schemas['MemberView'];
export type ModelOption = Schemas['ModelOption'];
export type ModelUsage = Schemas['ModelUsage'];
export type PoolBucket = Schemas['PoolBucket'];
export type PoolSummary = Schemas['PoolSummary'];
export type PoolUnit = Schemas['PoolUnit'];
export type PooledAcceptance = Schemas['PooledAcceptance'];
export type PrLinkView = Schemas['PrLinkView'];
export type PrChecks = Schemas['PrChecks'];
export type PrState = Schemas['PrState'];
export type PrStatus = Schemas['PrStatus'];
export type ProjectRepo = Schemas['ProjectRepo'];
export type RepoOption = Schemas['RepoOption'];
export type RepoView = Schemas['RepoView'];
export type RequestHandover = Schemas['RequestHandover'];
export type SandboxDesiredState = Schemas['SandboxDesiredState'];
export type SandboxSize = Schemas['SandboxSize'];
export type SandboxState = Schemas['SandboxState'];
export type SandboxView = Schemas['SandboxView'];
export type SetCredential = Schemas['SetCredential'];
export type SizeOption = Schemas['SizeOption'];
export type Skill = Schemas['Skill'];
export type SkillFile = Schemas['SkillFile'];
export type SkillId = Schemas['SkillId'];
export type SkillOption = Schemas['SkillOption'];
export type SkillSource = Schemas['SkillSource'];
export type SkillSummary = Schemas['SkillSummary'];
export type SkillVersion = Schemas['SkillVersion'];
export type SkillVersionSummary = Schemas['SkillVersionSummary'];
export type CreateSkill = Schemas['CreateSkill'];
export type UpdateSkill = Schemas['UpdateSkill'];
export type ImportSkill = Schemas['ImportSkill'];
export type AllowedFor = Schemas['AllowedFor'];
export type AllowedMode = Schemas['AllowedMode'];
export type RunnerCapabilities = Schemas['RunnerCapabilities'];
export type RunnerProfile = Schemas['RunnerProfile'];
export type RunnerList = Schemas['RunnerList'];
export type RunnerInput = Schemas['RunnerInput'];
export type RunnerPairing = Schemas['RunnerPairing'];
export type RunnerPairingInstaller = Schemas['RunnerPairingInstaller'];
export type RunnerPairingList = Schemas['RunnerPairingList'];
export type RunnerPairingSummary = Schemas['RunnerPairingSummary'];
export type RunnerPairingToken = Schemas['RunnerPairingToken'];
export type AddMachineChoice = Schemas['AddMachineChoice'];
export type AddMachineOption = Schemas['AddMachineOption'];
export type CloudConnectionOption = Schemas['CloudConnectionOption'];
export type CreateRunnerServer = Schemas['CreateRunnerServer'];
export type DestroyMode = Schemas['DestroyMode'];
export type DestroyRunnerServer = Schemas['DestroyRunnerServer'];
export type DigitalOceanChoices = Schemas['DigitalOceanChoices'];
export type DigitalOceanOptions = Schemas['DigitalOceanOptions'];
export type DigitalOceanRegion = Schemas['DigitalOceanRegion'];
export type DigitalOceanSize = Schemas['DigitalOceanSize'];
export type HelmTokenInput = Schemas['HelmTokenInput'];
export type HiddenWork = Schemas['HiddenWork'];
export type ProfileWork = Schemas['ProfileWork'];
export type RemainingKind = Schemas['RemainingKind'];
export type RemainingWork = Schemas['RemainingWork'];
export type RunnerHelmToken = Schemas['RunnerHelmToken'];
export type RunnerJoin = Schemas['RunnerJoin'];
export type RunnerJoinState = Schemas['RunnerJoinState'];
export type RunnerServer = Schemas['RunnerServer'];
export type RunnerServerConnection = Schemas['RunnerServerConnection'];
export type RunnerServerList = Schemas['RunnerServerList'];
export type RunnerServerOptions = Schemas['RunnerServerOptions'];
export type RunnerServerPairing = Schemas['RunnerServerPairing'];
export type RunnerServerRef = Schemas['RunnerServerRef'];
export type ServerDestroyCheck = Schemas['ServerDestroyCheck'];
export type ServerProvider = Schemas['ServerProvider'];
export type ServerState = Schemas['ServerState'];
export type ServerUsage = Schemas['ServerUsage'];
export type LimaRunnerStatus = Schemas['LimaRunnerStatus'];
export type LimaRunnerState = Schemas['LimaRunnerState'];
export type LimaSetupBody = Schemas['LimaSetupBody'];
export type LimaStep = Schemas['LimaStep'];
export type LimaStepId = Schemas['LimaStepId'];
export type LimaStepState = Schemas['LimaStepState'];
export type LimaRefusal = Schemas['LimaRefusal'];
export type LimaError = Schemas['LimaError'];
export type LimaSizes = Schemas['LimaSizes'];
export type LimaImageSource = Schemas['LimaImageSource'];
export type RunnerDiscovery = Schemas['RunnerDiscovery'];
export type DiscoveredMachine = Schemas['DiscoveredMachine'];
export type PairMachineInput = Schemas['PairMachineInput'];
export type PairingTokenInput = Schemas['PairingTokenInput'];
export type RunnerPatch = Schemas['RunnerPatch'];
export type EnableRunner = Schemas['EnableRunner'];
export type SetDefaultRunner = Schemas['SetDefaultRunner'];
export type SetProjectDefaultRunner = Schemas['SetProjectDefaultRunner'];
export type RunnerDefault = Schemas['RunnerDefault'];
export type ProjectRunnerDefault = Schemas['ProjectRunnerDefault'];
export type RunnerState = Schemas['RunnerState'];
export type RunnerOption = Schemas['RunnerOption'];
export type RunnerRef = Schemas['RunnerRef'];
export type RunnerChoices = Schemas['RunnerChoices'];
export type ContinueOnRunner = Schemas['ContinueOnRunner'];
export type ContinueOnRunnerResult = Schemas['ContinueOnRunnerResult'];
export type ContinueOutcome = Schemas['ContinueOutcome'];
export type ThreadSkillView = Schemas['ThreadSkillView'];
export type BuiltInOrigin = Schemas['BuiltInOrigin'];
export type ProjectOption = Schemas['ProjectOption'];
export type StepState = Schemas['StepState'];
export type StepView = Schemas['StepView'];
export type Thread = Schemas['Thread'];
export type ThreadAgent = Schemas['ThreadAgent'];
export type ThreadGit = Schemas['ThreadGit'];
export type ThreadKind = Schemas['ThreadKind'];
export type ThreadOptions = Schemas['ThreadOptions'];
export type ThreadPage = Schemas['ThreadPage'];
export type ThreadPatch = Schemas['ThreadPatch'];
export type ThreadPill = Schemas['ThreadPill'];
export type ThreadStatus = Schemas['ThreadStatus'];
export type ThreadSummary = Schemas['ThreadSummary'];
/** A subagent of a thread (TC7): one subagent-family tool call of the main agent. */
export type SubagentView = Schemas['SubagentView'];
export type SubagentStatus = Schemas['SubagentStatus'];
export type UpdateBucket = Schemas['UpdateBucket'];
export type UsageView = Schemas['UsageView'];
export type WaitingReason = Schemas['WaitingReason'];
export type EventOrigin = Schemas['EventOrigin'];
export type ApprovalKind = Schemas['ApprovalKind'];
export type ApprovalStatus = Schemas['ApprovalStatus'];
export type ApprovalDecision = Schemas['ApprovalDecision'];
export type ApprovalView = Schemas['ApprovalView'];
export type ResolveApproval = Schemas['ResolveApproval'];
export type SwitchDriver = Schemas['SwitchDriver'];
export type MessagePosted = Schemas['MessagePosted'];
export type ThreadCounts = Schemas['ThreadCounts'];
export type ConsolePreview = Schemas['ConsolePreview'];
export type ConsoleTicketResponse = Schemas['ConsoleTicketResponse'];
export type ConsolePreviewList = Schemas['ConsolePreviewList'];
export type Timestamp = Schemas['Timestamp'];
export type UserId = Schemas['UserId'];

/* Names the screens keep for schemas the server calls differently. */
export type EventsPage = Schemas['EventPage'];
export type EventView = Schemas['EventView'];
export type SendMessage = Schemas['PostMessage'];
export type PresenceBody = Schemas['PresenceSignal'];
export type AddPrLink = Schemas['LinkPr'];
export type WraptView = Schemas['HarnessInfo'];

/*
 * Realtime and chat event payloads. The server's OpenAPI document types an event as
 * `EventView { kind: string, data: unknown }`, so the typed `data` of each kind is written by
 * hand here. It mirrors crates/modules/threads/api/src/events/v1.rs (the `*Data` structs, the
 * `ToolFamily`, `ToolStatus`, `FileChange`, `PlanStatus` and `TurnStatus` enums and the `system`
 * codes documented on `SystemData`). Fields the Rust code skips when empty are optional.
 */
export type ToolFamily =
  'shell' | 'edit' | 'read' | 'search' | 'mcp' | 'web' | 'subagent' | 'other';
export type ToolStatus = 'ok' | 'error' | 'denied';
export type FileChange = 'created' | 'modified' | 'deleted' | 'renamed';
export type PlanStatus = 'pending' | 'in_progress' | 'completed';
export type TurnStatus = 'done' | 'interrupted' | 'failed';
export type PlanItem = { text: string; status: PlanStatus };

/** `system` event `data` (`SystemData` plus the members its doc comment lists per `code`). */
export type SystemEventData = {
  code: string;
  text: string;
  /** `pr.linked` */
  repo?: string;
  number?: number;
  url?: string;
  state?: PrState;
  /** `preview.opened` (`url` too) */
  port?: number;
  /** `resumed` */
  seconds?: number;
  image?: string;
  /** `capacity.waiting` */
  resumes_at?: string;
  /** `driver.switched` */
  to?: 'chat' | 'console';
  /** `message.undelivered`: the `seq` of the message that may not have reached the agent. */
  message?: number;
};

export type ThreadEventBase = {
  v: 1;
  /** The thread key, `TH-12`. */
  thread: string;
  seq: number;
  at: Timestamp;
  turn?: string;
  origin: EventOrigin;
  /**
   * The tool-use id of the subagent that produced the event (ADR-0052, TC7). Events inside a
   * subagent have it; the main agent's do not. The subagent itself is the main agent's
   * `tool.started` with family `subagent` and the matching `tool.completed`.
   */
  parent?: string;
};

/** The persisted events of `channel:thread:TH-n/output` and `GET /events` (`Event` in v1.rs). */
export type ThreadEventV1 = ThreadEventBase &
  (
    | { kind: 'turn.started'; data: { by?: string } }
    | { kind: 'turn.completed'; data: { status: TurnStatus; error?: string } }
    | {
        kind: 'message.user';
        data: {
          /** Absent when the text is over 64 KiB: `text_ref` (`blob:<id>`) holds it instead. */
          text?: string;
          text_ref?: string;
          attachments?: { name: string; file_id?: string }[];
          by?: string;
          /** The `seq` of the message this one repeats (`message.undelivered`, sent again). */
          resend_of?: number;
        };
      }
    | { kind: 'message.agent'; data: { msg_id: string; text: string } }
    | { kind: 'reasoning'; data: { summary?: string } }
    | {
        kind: 'tool.started';
        data: {
          call_id: string;
          family: ToolFamily;
          name: string;
          server?: string;
          /** The Wrapt module the tool belongs to (icon), such as `tasks`. */
          module?: string;
          input: unknown;
        };
      }
    | {
        kind: 'tool.completed';
        data: {
          call_id: string;
          status: ToolStatus;
          summary?: string;
          exit_code?: number;
          output_ref?: string;
          output?: string;
          family?: ToolFamily;
          name?: string;
        };
      }
    | {
        kind: 'file.changed';
        data: {
          path: string;
          change: FileChange;
          additions?: number;
          deletions?: number;
          diff_ref?: string;
          diff?: string;
        };
      }
    | { kind: 'plan.updated'; data: { items: PlanItem[] } }
    | {
        kind: 'approval.requested';
        data: { approval_id: string; call_id?: string; kind: ApprovalKind; details: unknown };
      }
    | {
        kind: 'approval.resolved';
        data: { approval_id: string; decision: ApprovalDecision; by?: string; message?: string };
      }
    | {
        kind: 'usage';
        data: {
          model: string;
          input: number;
          cache_read: number;
          cache_write: number;
          output: number;
        };
      }
    | { kind: 'system'; data: SystemEventData }
  );

export type ThreadEventKind = ThreadEventV1['kind'];

/**
 * The ephemeral events of `channel:thread:TH-n/delta` (never persisted). `text` and `chunk` are
 * incremental: only what was added since the previous delta of the same `msg_id` or `call_id`
 * (`MessageAgentDeltaData`, `ToolOutputDeltaData`). There is no persisted tool output event; the
 * final output is on `tool.completed`.
 */
export type ThreadDeltaEventV1 = Omit<ThreadEventBase, 'seq'> & { seq?: number } & (
    | { kind: 'message.agent.delta'; data: { msg_id: string; text: string } }
    | { kind: 'tool.output.delta'; data: { call_id: string; chunk: string } }
  );

// OV5d (ADR-0125 section 7): who pays for AI.
export type AiPayerChoice = Schemas['AiPayerChoice'];
export type AiPayerOption = Schemas['AiPayerOption'];
export type AiPayerView = Schemas['AiPayerView'];
export type SetAiPayer = Schemas['SetAiPayer'];
