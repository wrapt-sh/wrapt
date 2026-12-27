/**
 * The CRM DTOs the screens use (CC4b): the generated OpenAPI types, named once in
 * `@wrapt/api-client/platform` (`crm.ts`). Nothing is mirrored by hand.
 */
export type {
  AccountLink,
  AddContact,
  AddSuggestion,
  BillingStatus,
  Board,
  BoardColumn,
  CloseDeal,
  CloseOutcome,
  Company,
  CompanyPage,
  CompanyPatch,
  CompanyRevenue,
  CompanyRow,
  CompanyStatus,
  CompanyView,
  Contact,
  ContactPatch,
  CreateCompany,
  CreateDeal,
  CreatePerson,
  CustomFieldDefinition,
  Deal,
  DealCard,
  DealPatch,
  DealStatus,
  DealConflict,
  DealSummary,
  DealSurvivor,
  EntityRef,
  Evidence,
  FieldValue,
  FollowUpSignal,
  MergeBlocked,
  MergeCompany,
  MergeFieldDiff,
  MergeMoves,
  MergePerson,
  MergePreview,
  MergeSide,
  MoveDeal,
  NextAction,
  NextActionKind,
  Person,
  PersonPage,
  PersonPatch,
  PersonRow,
  Pipeline,
  Proposed,
  ProposalView,
  Provenance,
  ProductHealth,
  Relationship,
  ReopenDeal,
  Resolution,
  RevenueCustomerRow,
  RevenueLine,
  RevenueTotal,
  SetNextAction,
  Signal,
  SignalCompany,
  SignalCount,
  SignalCounts,
  SignalLine,
  SignalModule,
  SignalPage,
  SignalRuleKey,
  SignalSeverity,
  Stage,
  StageKind,
  Suggestion,
  TimelineItem,
  TimelinePage,
} from '@wrapt/api-client/platform';

/**
 * The kind groups of the timeline filter chips (`GET /companies/{key}/timeline?kinds=`). There is
 * no `email` group: `email.sent` shows in the unfiltered timeline only (ADR-0110 as implemented).
 */
export const TIMELINE_KINDS = [
  'crm',
  'meeting',
  'task',
  'note',
  'signal',
  'web',
  'product',
  'revenue',
  'ab',
] as const;
export type TimelineKind = (typeof TIMELINE_KINDS)[number];

/** The company views of the list switcher (`GET /companies?view=`). */
export const COMPANY_VIEWS = ['relevant', 'all', 'hidden', 'customers'] as const;
export type CompanyViewKey = (typeof COMPANY_VIEWS)[number];

/** Which collection a ref prefix lives in (`C-`, `D-`, `P-`). */
export type CrmKind = 'company' | 'deal' | 'person';
