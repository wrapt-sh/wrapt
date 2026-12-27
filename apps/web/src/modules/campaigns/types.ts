/*
 * The Campaigns types. Every DTO is the generated OpenAPI schema of `@wrapt/api-client`
 * (`platform/campaigns.ts`); nothing is mirrored by hand. Two things are added here:
 *
 * - the constant lists and narrow unions the screens switch over (the statuses, the types, the
 *   lifecycle actions, the guards and the error codes), each checked against the generated enum;
 * - the DTOs with their optional members made required (`Required<...>`). The server always sends
 *   an optional member as `null` (no `skip_serializing_if`), and utoipa only marks it optional, so
 *   the screens read `null`, never `undefined`.
 *
 * Dates are `YYYY-MM-DD`, instants are ISO 8601, money is minor units plus an ISO 4217 code.
 * Enums are lowercase snake_case strings, as the server sends them. The admin setting
 * `campaigns.link_hosts` holds the destination host allow-list (no screen yet).
 */
import type { Paths } from '@wrapt/api-client/client';
import type {
  Campaign as ApiCampaign,
  CampaignBurn,
  CampaignCloseRequest,
  CampaignCondition,
  CampaignCorrectVerdict,
  CampaignCreate,
  CampaignDecision,
  CampaignFeedbackToTask,
  CampaignFilter,
  CampaignGoal,
  CampaignGoalModel,
  CampaignGroup as ApiGroup,
  CampaignGroupedPage as ApiGroupedPage,
  CampaignLink as ApiLink,
  CampaignLinkKind,
  CampaignMoney,
  CampaignMoveStage,
  CampaignNewFeedback,
  CampaignNewVerdict,
  CampaignNewLinkResult,
  CampaignNewPartner,
  CampaignNewPartnerLink,
  CampaignNewSpend,
  CampaignNewTask,
  CampaignNewTrackedLink,
  CampaignPage as ApiPage,
  CampaignPartner as ApiPartner,
  CampaignPartnerAccess,
  CampaignPartnerAccessInput,
  CampaignPartnerAccessKind,
  CampaignPartnerAccessProposal,
  CampaignPartnerDeliverable,
  CampaignPartnerDeliverableInput,
  CampaignPartnerDeliverableKind,
  CampaignPartnerDeliverableStatus,
  CampaignPartnerDetail as ApiPartnerDetail,
  CampaignPartnerEvent,
  CampaignPartnerEventKind,
  CampaignPartnerFeedback,
  CampaignPartnerLink,
  CampaignPartnerLinkResult,
  CampaignPartnerPersonRef,
  CampaignPartnerPage as ApiPartnerPage,
  CampaignPartnerPatch,
  CampaignPartnerReach,
  CampaignPartnerStage,
  CampaignPartnerTraffic,
  CampaignPatch as ApiPatch,
  CampaignPause,
  CampaignProposed,
  CampaignQueryRequest,
  CampaignReadoutWindow,
  CampaignReopen,
  CampaignSetGoal,
  CampaignSpendEntry,
  CampaignSpendPatch,
  CampaignSpendSummary,
  CampaignStatus,
  CampaignStop,
  CampaignStopInfo,
  CampaignStopReason,
  CampaignTaskIndexRow,
  CampaignTemplate,
  CampaignTrackedLink,
  CampaignType,
  CampaignUserRef,
  CampaignUtmRequest,
  CampaignUtmResult,
  CampaignVerdict,
  CampaignVisibility,
  CampaignWindowKey,
  CampaignWindowState,
  CampaignAdAccount,
  CampaignAdAccountList,
  CampaignAdAccountPatch,
  CampaignAdConnector,
  CampaignAdConnectorList,
  CampaignAdImportRun,
  CampaignAdObject,
  CampaignAdObjectList,
  CampaignAdObjectPatch,
  CampaignAdObjectSuggestion,
  CampaignAdResync,
  CampaignAdUnattributed,
  CampaignAdUnattributedList,
  CampaignImportOverlap,
  CampaignImportReach,
  CampaignImportSource,
  CampaignImportSummary,
  CampaignAttendeeImport,
  CampaignAttendeeInvalid,
  CampaignAttendeeLinked,
  CampaignAttendeeSuggested,
  CampaignCalendar,
  CampaignCalendarItem,
  CampaignCalendarMarker,
  CampaignCalendarPin,
  CampaignChangeCurrency,
  CampaignCurrency,
  CampaignExperiment,
  CampaignExperimentAb,
  CampaignExperimentLift,
  CampaignLiftUnavailable,
  CampaignHoldout,
  CampaignImportAttendees,
  CampaignOtherCurrencyCampaign,
  CampaignOtherCurrencyRows,
  CampaignOtherCurrencySpend,
  CampaignPortfolio,
  CampaignPortfolioFigures,
  CampaignPortfolioGroup,
  CampaignPortfolioRow,
  CampaignSetExperiment,
  CampaignTemplateEditable,
  CampaignTemplateInput,
  CampaignTemplatePatch,
} from '@wrapt/api-client/platform';

// ---- enums -------------------------------------------------------------------------------

export const CAMPAIGN_STATUSES = [
  'draft',
  'planned',
  'live',
  'paused',
  'stopped',
  'completed',
  'measuring',
  'closed',
] as const satisfies readonly CampaignStatus[];
export type { CampaignStatus };

export const CAMPAIGN_TYPES = [
  'thought_leadership',
  'paid_ads',
  'webinar',
  'event',
  'outreach',
  'content',
  'partnership',
  'pr',
  'launch',
  'referral',
  'other',
] as const satisfies readonly CampaignType[];
export type { CampaignType };

export const VISIBILITIES = ['org', 'restricted'] as const satisfies readonly CampaignVisibility[];
export type Visibility = CampaignVisibility;

export const GOAL_MODELS = [
  'first',
  'influenced',
  'last_non_direct',
  'observational',
] as const satisfies readonly CampaignGoalModel[];
export type GoalModel = CampaignGoalModel;

export const STOP_REASONS = [
  'goal_met_early',
  'not_performing',
  'budget',
  'out_of_capacity',
  'strategy_change',
  'other',
] as const satisfies readonly CampaignStopReason[];
export type StopReason = CampaignStopReason;

export const LINK_KINDS = [
  'brief',
  'creative',
  'landing_page',
  'tracker',
  'recording',
] as const satisfies readonly CampaignLinkKind[];
export type LinkKind = CampaignLinkKind;

export const WINDOW_KEYS = [
  'launch_30',
  'launch_90',
  'stop_30',
  'stop_90',
] as const satisfies readonly CampaignWindowKey[];
export type WindowKey = CampaignWindowKey;

export const WINDOW_STATES = [
  'scheduled',
  'ready',
  'taken',
  'waived',
] as const satisfies readonly CampaignWindowState[];
export type WindowState = CampaignWindowState;

/** The lifecycle actions this lane calls (`:take` and `:close` belong to CM3b). */
export const LIFECYCLE_ACTIONS = [
  'plan',
  'launch',
  'pause',
  'resume',
  'stop',
  'complete',
  'measure',
  'reopen',
] as const;
export type LifecycleAction = (typeof LIFECYCLE_ACTIONS)[number];

/** Every action name `allowed_actions` can hold, including the ones other packages own. */
export type AllowedAction = LifecycleAction | 'close' | 'correct_verdict';

export const GUARDS = [
  'owner',
  'dates',
  'channels',
  'goal',
  'slug',
  'tracking',
  'reason',
  'verdict',
  'readouts',
] as const;
export type Guard = (typeof GUARDS)[number];

// ---- errors ------------------------------------------------------------------------------

/** The stable error codes of CM1 section 4 and the amendments. */
export const CAMPAIGN_ERROR_CODES = [
  'campaigns.invalid_transition',
  'campaigns.guard_failed',
  'campaigns.slug_taken',
  'campaigns.slug_locked',
  'campaigns.goal_reason_required',
  'campaigns.unknown_metric',
  'campaigns.unknown_person',
  'campaigns.link_code_taken',
  'campaigns.not_admin',
  'campaigns.closed',
  'campaigns.commitment_in_create',
  'campaigns.agent_unsupported',
  'campaigns.window_not_ready',
  'campaigns.partner_exists',
  'campaigns.partner_stage_needs_access',
  'campaigns.partner_link_exists',
  'campaigns.feedback_space_missing',
  'campaigns.unmeasured_metric',
  'campaigns.lookback_out_of_range',
  'campaigns.override_reason_required',
  'campaigns.lead_exists',
  'campaigns.evidence_required',
  'campaigns.person_erased',
  'campaigns.alias_conflict',
] as const;
export type CampaignErrorCode = (typeof CAMPAIGN_ERROR_CODES)[number];

/**
 * The extension fields a campaigns problem document carries next to the platform's (CM1 A10).
 * The problem's own `code` stays generic (`conflict`, `validation_failed`, `forbidden`,
 * `version_conflict`, ...); the module's code is `module_code`.
 */
export interface CampaignProblemExtras {
  /** The module code, for example `campaigns.guard_failed`. */
  module_code?: CampaignErrorCode;
  /** `campaigns.guard_failed`: which guard stopped the action. */
  guard?: Guard;
  /** `412`: the version the campaign has now. */
  current_version?: number;
}

// ---- read DTOs ---------------------------------------------------------------------------

/** A person with the name: the UI never shows a bare id. */
export type UserRef = CampaignUserRef;
export type Money = CampaignMoney;

/**
 * A spend figure as either API generation sends it: CM7a's single optional `Money` (`null` when
 * nothing was spent), or the older per-currency list. Screens read it only through
 * `singleMoney` (`currency-model.ts`): never summed, never converted.
 */
export type SpendValue = Money | Money[] | null;

/** The editor's JSON document (`@wrapt/editor`), opaque here. */
export type EditorDoc = Record<string, unknown>;

export type CampaignLink = ApiLink;
export type StopRecord = Required<CampaignStopInfo>;
export type Decision = CampaignDecision;
export type Verdict = Required<CampaignVerdict>;
export type Goal = Required<CampaignGoal>;

export type Campaign = Omit<
  Required<ApiCampaign>,
  'allowed_actions' | 'description' | 'goal' | 'spend_total' | 'stop' | 'verdict'
> & {
  /** Everything spent, in the company currency; `null` or empty when nothing was entered. */
  spend_total: SpendValue;
  /** The lifecycle actions the caller may take now (state and role; guards are checked on call). */
  allowed_actions: AllowedAction[];
  description: EditorDoc | null;
  goal: Goal | null;
  stop: StopRecord | null;
  verdict: Verdict | null;
};

export type TrackedLink = Required<CampaignTrackedLink>;

/** What a created link answers with: the link itself (flat) and the warning codes. */
export type CreatedTrackedLink = Required<CampaignNewLinkResult>;

/** A change of a spend entry: the JSON objects of the fields before and after. */
export interface SpendHistoryEntry {
  at: string;
  by: UserRef;
  from: Record<string, unknown>;
  to: Record<string, unknown>;
}

export type SpendEntry = Omit<Required<CampaignSpendEntry>, 'history'> & {
  history: SpendHistoryEntry[];
};

export type BurnRow = Required<CampaignBurn>;

export type SpendSummary = Omit<Required<CampaignSpendSummary>, 'items' | 'burn' | 'totals'> & {
  items: SpendEntry[];
  /** CM7a: one row, or `null` without spend; the older read sent a row per currency. */
  burn?: BurnRow | BurnRow[] | null;
  /** CM7a: the single total, `null` without spend. */
  total?: Money | null;
  /** The older per-currency totals; read through `spendTotalOf`. */
  totals?: Money[];
  /** Rows left out of the total because they are in another currency (CM7a). */
  other_currency_rows?: number;
};

export type TaskIndexRow = Required<CampaignTaskIndexRow>;
export type ReadoutWindow = Required<CampaignReadoutWindow>;
export type Template = Required<CampaignTemplate>;

// ---- V1 (CM7a): currency, calendar, portfolio, attendee import, holdout, template editor ----
// Generated types (`platform/campaigns.ts`). The server sends an optional member as `null`, so the
// read DTOs are made required all the way down; request bodies stay as generated.

/** Every optional member required, in nested objects and lists too (`null` stays a value). */
type Req<T> = T extends readonly (infer U)[]
  ? Req<U>[]
  : T extends object
    ? { [K in keyof T]-?: Req<T[K]> }
    : T;

export type CompanyCurrency = Req<CampaignCurrency>;
export type ChangeCurrency = CampaignChangeCurrency;
export type OtherCurrencyRows = Req<CampaignOtherCurrencyRows>;
export type OtherCurrencyCampaign = Req<CampaignOtherCurrencyCampaign>;
export type OtherCurrencySpend = Req<CampaignOtherCurrencySpend>;

export type Calendar = Req<CampaignCalendar>;
export type CalendarItem = Req<CampaignCalendarItem>;
export type CalendarMarker = Req<CampaignCalendarMarker>;
export type CalendarPin = Req<CampaignCalendarPin>;

export type Portfolio = Req<CampaignPortfolio>;
export type PortfolioFigures = Req<CampaignPortfolioFigures>;
export type PortfolioGroup = Req<CampaignPortfolioGroup>;
export type PortfolioRow = Req<CampaignPortfolioRow>;

export type ImportAttendees = CampaignImportAttendees;
export type AttendeeImport = Req<CampaignAttendeeImport>;
export type AttendeeLinked = Req<CampaignAttendeeLinked>;
export type AttendeeSuggested = Req<CampaignAttendeeSuggested>;
export type AttendeeInvalid = Req<CampaignAttendeeInvalid>;

export type Experiment = Req<CampaignExperiment>;
export type ExperimentAb = Req<CampaignExperimentAb>;
export type ExperimentLift = Req<CampaignExperimentLift>;
export type LiftUnavailable = CampaignLiftUnavailable;
export type Holdout = Req<CampaignHoldout>;
export type SetExperiment = CampaignSetExperiment;

/** The listed template with the `version` and `updated_at` the editor needs. */
export type TemplateEditable = Template &
  Pick<CampaignTemplateEditable, 'version' | 'updated_at' | 'funnel_emphasis'>;
export type TemplateInput = CampaignTemplateInput;
export type TemplatePatch = CampaignTemplatePatch;

/** The platform's cursor page of campaigns. */
export type CampaignPage = Omit<ApiPage, 'items'> & { items: Campaign[] };

// ---- request bodies ----------------------------------------------------------------------

export type SetGoal = CampaignSetGoal;
/** `utm_content` is not an input: it is the link code. */
export type NewTrackedLink = CampaignNewTrackedLink;
export type CreateCampaign = CampaignCreate;
/** A merge patch; `type` only in draft. */
export type CampaignPatch = ApiPatch;
export type PauseBody = CampaignPause;
export type StopBody = CampaignStop;
export type ReopenBody = CampaignReopen;

/** The bodies of the lifecycle actions by name. */
export interface LifecycleBodies {
  plan: Record<string, never>;
  launch: Record<string, never>;
  pause: PauseBody;
  resume: Record<string, never>;
  stop: StopBody;
  complete: Record<string, never>;
  measure: Record<string, never>;
  reopen: ReopenBody;
}

/**
 * `POST /campaigns/{key}:correctVerdict` (camelCase because the router rejects underscores in
 * action names). Not used by a screen yet: a closed campaign's verdict is corrected by its owner
 * or an admin, and the correction is logged server side.
 */
export type CorrectVerdictBody = CampaignCorrectVerdict;
export type NewSpend = CampaignNewSpend;
export type SpendPatch = CampaignSpendPatch;
export type NewTask = CampaignNewTask;
export type UtmRequest = CampaignUtmRequest;
export type UtmResult = CampaignUtmResult;

/** What a held agent write answers with (`202`): the proposal and where to review it. */
export type Proposed = CampaignProposed;

// ---- list query --------------------------------------------------------------------------

/**
 * The fields the list may be sorted by: those the backend registers as sortable. `status` and
 * `key` are not sortable (status is a grouping, the key is the tie-break), and the instant is
 * `updated_at`, not `updated`.
 */
export const SORT_FIELDS = ['name', 'start', 'updated_at'] as const;
export type SortField = (typeof SORT_FIELDS)[number];
/** The grouping fields; grouping is `POST /campaigns:query` (a `GET /campaigns` refuses `group`). */
export const GROUP_FIELDS = ['status', 'type'] as const;
export type GroupField = (typeof GROUP_FIELDS)[number];

export type QueryCondition = CampaignCondition;
export type QueryFilter = CampaignFilter;
/** The body of `POST /campaigns:query`: the canonical collection query. */
export type QueryBody = CampaignQueryRequest;

/** One group of a grouped answer (a board column): its rows, count and own cursor. */
export type CampaignGroup = Omit<ApiGroup, 'items'> & { items: Campaign[] };

/** What `POST /campaigns:query` answers with `group_by`. */
export type CampaignGroupedPage = Omit<ApiGroupedPage, 'groups'> & { groups: CampaignGroup[] };

// ---- partners (CM4) ----------------------------------------------------------------------

/** The partner pipeline in column order; `declined` is the closing column (mockup `CP_STAGES`). */
export const PARTNER_STAGES = [
  'researching',
  'contacted',
  'replied',
  'access_granted',
  'review_published',
  'followed_up',
  'declined',
] as const satisfies readonly CampaignPartnerStage[];
export type PartnerStage = CampaignPartnerStage;

/** The column labels of the mockup's `CP_STAGES`, plus `Declined`. */
export const PARTNER_STAGE_LABEL: Readonly<Record<PartnerStage, string>> = {
  researching: 'Researching',
  contacted: 'Contacted',
  replied: 'Replied',
  access_granted: 'Access granted',
  review_published: 'Review published',
  followed_up: 'Followed up',
  declined: 'Declined',
};

export const ACCESS_KINDS = [
  'trial',
  'free_plan',
  'other',
] as const satisfies readonly CampaignPartnerAccessKind[];
export type AccessKind = CampaignPartnerAccessKind;

export const DELIVERABLE_KINDS = [
  'review',
  'post',
  'video',
  'other',
] as const satisfies readonly CampaignPartnerDeliverableKind[];
export type DeliverableKind = CampaignPartnerDeliverableKind;

export const DELIVERABLE_STATUSES = [
  'planned',
  'published',
  'dropped',
] as const satisfies readonly CampaignPartnerDeliverableStatus[];
export type DeliverableStatus = CampaignPartnerDeliverableStatus;

/** `mail_sent` is provisional (ADR-0110, ML1): the generated enum gains it with the backend. */
export type PartnerEventKind = CampaignPartnerEventKind | 'mail_sent';

export type PartnerAccess = Required<CampaignPartnerAccess>;
export type PartnerAccessProposal = CampaignPartnerAccessProposal;
export type PartnerDeliverable = Required<CampaignPartnerDeliverable>;
export type PartnerReach = CampaignPartnerReach;
/** `signups` is always `null` for now (no sign-ups per link): never render it as zero. */
export type PartnerTraffic = Required<CampaignPartnerTraffic>;
export type PartnerLink = CampaignPartnerLink;
export type PartnerEvent = Omit<Required<CampaignPartnerEvent>, 'kind'> & {
  kind: PartnerEventKind;
};
export type PartnerFeedback = Required<CampaignPartnerFeedback>;
/** A person by name; `key` is `null` after the person was erased. */
export type PartnerPersonRef = Required<CampaignPartnerPersonRef>;

/** The members that hold optional members of their own are made required too. */
export type Partner = Omit<
  Required<ApiPartner>,
  'access' | 'deliverables' | 'person' | 'traffic'
> & {
  access: PartnerAccess | null;
  deliverables: PartnerDeliverable[];
  person: PartnerPersonRef;
  traffic: PartnerTraffic | null;
};

/** The partner with its history (newest first), its feedback and the people its link credited. */
export type PartnerDetail = Omit<
  Required<ApiPartnerDetail>,
  'partner' | 'events' | 'feedback' | 'lead_persons'
> & {
  partner: Partner;
  events: PartnerEvent[];
  feedback: PartnerFeedback[];
  lead_persons: PartnerPersonRef[];
};

/** What `:createLink` answers with: the partner with its link, the link and the warnings. */
export type PartnerLinkResult = Omit<Required<CampaignPartnerLinkResult>, 'partner' | 'link'> & {
  partner: Partner;
  link: TrackedLink;
};

/** The cursor page of partners. */
export type PartnerPage = Omit<ApiPartnerPage, 'items'> & { items: Partner[] };

export type NewPartner = CampaignNewPartner;
/** A merge patch; `deliverables` is the whole list. */
export type PartnerPatch = CampaignPartnerPatch;
export type DeliverableInput = CampaignPartnerDeliverableInput;
export type MoveStageBody = CampaignMoveStage;
export type AccessInput = CampaignPartnerAccessInput;
export type NewPartnerLink = CampaignNewPartnerLink;
export type NewFeedback = CampaignNewFeedback;
export type FeedbackToTask = CampaignFeedbackToTask;

// ---- measurement (CM3b) ------------------------------------------------------------------

/*
 * The measurement DTOs are generated too, but `@wrapt/api-client/platform` does not name them
 * yet, so they are read off the operations of `Paths` (the same generated schema). Each is made
 * required the same way as above: the server sends every optional member as `null`.
 */
type JsonOf<T> = T extends { content: { 'application/json': infer J } } ? J : never;
type Reply<Op, Status extends number> = Op extends { responses: infer R }
  ? Status extends keyof R
    ? JsonOf<R[Status]>
    : never
  : never;
type BodyOf<Op> = Op extends { requestBody: { content: { 'application/json': infer B } } }
  ? B
  : never;

type MeasurementOp = Paths['/api/v1/campaigns/{key}/measurement']['get'];
type ApiMeasurement = Reply<MeasurementOp, 200>;
type FunnelOp = Paths['/api/v1/campaigns/{key}/funnel']['get'];
type ApiFunnel = Reply<FunnelOp, 200>;
type LeadsOp = Paths['/api/v1/campaigns/{key}/leads']['get'];
type ApiLeadsPage = Reply<LeadsOp, 200>;
type ApiLead = ApiLeadsPage['items'][number];

export const PACING_LABELS = ['ahead', 'on_pace', 'behind', 'no_data'] as const;
export type PacingLabel = (typeof PACING_LABELS)[number];

export const LEAD_MODELS = ['sourced', 'influenced', 'last_non_direct'] as const;
export type LeadModel = (typeof LEAD_MODELS)[number];

export const LEAD_BASES = ['touch', 'self_reported', 'event_import', 'code', 'manual'] as const;
export type LeadBasisKind = (typeof LEAD_BASES)[number];

export const FUNNEL_STAGES = [
  'spend',
  'reach',
  'engagement',
  'leads',
  'qualified',
  'pipeline',
  'won',
] as const;
export type FunnelStageKey = (typeof FUNNEL_STAGES)[number];

export type GoalProgress = Required<NonNullable<ApiMeasurement['goal']>>;
export type Pacing = Required<NonNullable<ApiMeasurement['pacing']>>;
export type Views = ApiMeasurement['views'];
export type Coverage = Required<ApiMeasurement['coverage']>;
export type Impact = Required<NonNullable<ApiMeasurement['impact']>>;
export type SecondaryMetric = Required<ApiMeasurement['secondary'][number]>;
export type GuardrailMetric = Required<ApiMeasurement['guardrails'][number]>;

/** `GET /campaigns/{key}/measurement`: goal, pacing, views, coverage, impact and metrics. */
export type Measurement = Omit<
  Required<ApiMeasurement>,
  'goal' | 'pacing' | 'impact' | 'coverage' | 'secondary' | 'guardrails'
> & {
  goal: GoalProgress | null;
  pacing: Pacing | null;
  impact: Impact | null;
  coverage: Coverage;
  secondary: SecondaryMetric[];
  guardrails: GuardrailMetric[];
};

export type FunnelStage = Omit<Required<ApiFunnel['stages'][number]>, 'key'> & {
  key: FunnelStageKey;
};
export type PipelinePerSpend = Required<ApiFunnel['pipeline_per_spend']>;
export type FunnelLink = ApiFunnel['per_link'][number];

/** `GET /campaigns/{key}/funnel`: the stages in order, pipeline per spend and sessions per link. */
export type Funnel = Omit<Required<ApiFunnel>, 'stages' | 'pipeline_per_spend'> & {
  stages: FunnelStage[];
  pipeline_per_spend: PipelinePerSpend;
};

export type LeadEvidence = Required<NonNullable<ApiLead['bases'][number]['evidence']>>;
export type LeadBasis = Omit<
  Required<ApiLead['bases'][number]>,
  'evidence' | 'created_by' | 'basis'
> & {
  basis: LeadBasisKind;
  evidence: LeadEvidence | null;
  created_by: UserRef | null;
};

/** A person on the lead list; `person` is `null` without `dc:crm.pii` (the key stays a count). */
export type Lead = Omit<Required<ApiLead>, 'bases' | 'person' | 'company' | 'models'> & {
  bases: LeadBasis[];
  person: { name: string } | null;
  company: { key: string; name: string } | null;
  models: LeadModel[];
};

export type LeadPage = Omit<ApiLeadsPage, 'items'> & { items: Lead[] };

type ApiAliases = Reply<Paths['/api/v1/campaigns/{key}/aliases']['get'], 200>;
type ApiUnmapped = Reply<Paths['/api/v1/campaigns/unmapped-answers']['get'], 200>;
/** A normalised CRM answer mapped to the campaign. */
export type Alias = ApiAliases[number];
/** An answer that no alias or link code matched, with how many times it came in. */
export type UnmappedAnswer = ApiUnmapped[number];

type ApiReadout = Reply<Paths['/api/v1/campaigns/{key}/readouts/{window}:take']['post'], 200>;
/** What `:take` and `:waive` answer with. */
export type Readout = Required<ApiReadout>;

type ApiHeadline = Reply<Paths['/api/v1/campaigns/{key}:headline']['get'], 200>;
export type Headline = Omit<Required<ApiHeadline>, 'goal'> & {
  goal: Required<NonNullable<ApiHeadline['goal']>> | null;
};

export type NewLead = BodyOf<Paths['/api/v1/campaigns/{key}/leads']['post']>;
export type RetractLead = BodyOf<Paths['/api/v1/campaigns/{key}/leads:retract']['post']>;
export type NewAlias = BodyOf<Paths['/api/v1/campaigns/{key}/aliases']['post']>;
export type MapAnswer = BodyOf<Paths['/api/v1/campaigns/unmapped-answers:map']['post']>;
export type DismissAnswer = BodyOf<Paths['/api/v1/campaigns/unmapped-answers:dismiss']['post']>;
/** `text` is an editor document (optional); `from_draft` is deferred (plan decision 7). */
export type TakeReadout = BodyOf<Paths['/api/v1/campaigns/{key}/readouts/{window}:take']['post']>;
export type WaiveReadout = BodyOf<Paths['/api/v1/campaigns/{key}/readouts/{window}:waive']['post']>;
/**
 * Read off the schemas, not the operation: the generated `campaigns_close` body resolves to the
 * privacy module's `CloseBody` (same schema name), which has no verdict.
 */
export type CloseBody = CampaignCloseRequest;
/** `met` is omitted to use the computed value; an override needs its reason. */
export type NewVerdict = CampaignNewVerdict;

// ---- ad-spend import (CM6d, ADR-0108) ----------------------------------------------------

/** An ad account of a platform in one project. */
export type AdAccount = Required<CampaignAdAccount>;
export type AdAccountList = Omit<CampaignAdAccountList, 'items'> & { items: AdAccount[] };
/** `status` switches an account `on` or `off` (admins only); `backfill_from` is optional. */
export type AdAccountPatch = CampaignAdAccountPatch;
/** A window to read again; both ends optional (the server's default is the last 90 days). */
export type AdResync = CampaignAdResync;
export type AdImportRun = Required<CampaignAdImportRun>;
/** One ad connector of the server: installed, and connected (an organization connection exists). */
export type AdConnector = CampaignAdConnector;
export type AdConnectorList = CampaignAdConnectorList;
/** Imported spend of no campaign, for one platform and month. */
export type AdUnattributed = CampaignAdUnattributed;
export type AdUnattributedList = CampaignAdUnattributedList;
export type AdSuggestion = CampaignAdObjectSuggestion;
/**
 * An ad campaign or ad set. The CM6d members may be absent from an older server, so they are
 * optional here; the screens read them through the model's helpers.
 */
export type AdObject = Omit<
  Required<CampaignAdObject>,
  'utm_values' | 'suggestion' | 'parent_name'
> & {
  utm_values?: string[];
  suggestion?: AdSuggestion | null;
  parent_name?: string | null;
};
export type AdObjectList = Omit<CampaignAdObjectList, 'items'> & { items: AdObject[] };
/** Exactly one of `campaign` (map, or `null` to clear) or `ignored` (with `ignore_reason`). */
export type AdObjectPatch = CampaignAdObjectPatch;
/** The state filter of the objects read. */
export const AD_OBJECT_STATES = [
  'queue',
  'all',
  'unmapped',
  'ambiguous',
  'mapped',
  'ignored',
] as const;
export type AdObjectState = (typeof AD_OBJECT_STATES)[number];
/** The status of an ad account. */
export const AD_ACCOUNT_STATUSES = [
  'active',
  'off',
  'needs_reauth',
  'unavailable',
  'blocked_currency',
  'needs_setup',
] as const;
export type AdAccountStatus = (typeof AD_ACCOUNT_STATUSES)[number];

export type ImportSource = Required<CampaignImportSource>;
export type ImportReach = Required<CampaignImportReach>;
export type ImportOverlap = CampaignImportOverlap;
/** `GET /campaigns/{key}/import`: spend by platform, reach per object and hand-entry overlaps. */
export type CampaignImport = Omit<CampaignImportSummary, 'sources' | 'reach'> & {
  sources: ImportSource[];
  reach: ImportReach[];
};
