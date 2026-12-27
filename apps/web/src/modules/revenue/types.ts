import type { Paths } from '@wrapt/api-client/client';
import type { RevenueStatus } from '@wrapt/api-client/platform';

/** Whether Stripe can be read here and the project's accounts, for people without the data class. */
export type StripeCatalog =
  Paths['/api/v1/revenue/catalog']['get']['responses'][200]['content']['application/json'];

/** A running import of an account's Stripe history. */
export type ImportProgress = NonNullable<RevenueStatus['imports']>[number];

/** The Revenue DTOs the screens use: the generated OpenAPI types (`@wrapt/api-client/platform`). */
export type {
  BuildFailure,
  BuildSummary,
  CashDay,
  CashflowReport,
  CashWindow,
  ChurnBucket,
  ChurnReport,
  CohortCell,
  CohortMatrix,
  CohortMode,
  CohortPeriod,
  CohortRow,
  MeteredReport,
  MeteredRow,
  MovementBucket,
  MovementList,
  MovementRow,
  MovementSeries,
  MrrPoint,
  MrrSeries,
  PrepaymentRow,
  RevenueAcceptSuggestion as AcceptSuggestion,
  RevenueBackfillSource as BackfillSource,
  RevenueCompanyChip,
  RevenueCreateExclusion as CreateExclusion,
  RevenueCreateMrrOverride as CreateMrrOverride,
  RevenueCreatePriceOverride as CreatePriceOverride,
  RevenueExclusion as Exclusion,
  RevenueExclusionList as ExclusionList,
  RevenueLinkCustomer as LinkCustomer,
  RevenueLinkResult as LinkResult,
  RevenueLinkSuggestion as LinkSuggestion,
  RevenueMethodology as Methodology,
  RevenueMethodologyChange as MethodologyChange,
  RevenueMrrOverride as MrrOverride,
  RevenueMrrOverrideList as MrrOverrideList,
  RevenuePriceOverride as PriceOverride,
  RevenuePriceOverrideList as PriceOverrideList,
  RevenueRecordMethodologyChange as RecordMethodologyChange,
  RevenueReplaySource as ReplaySource,
  RevenueSeatSettings as SeatSettings,
  RevenueSeatSettingsPatch as SeatSettingsPatch,
  RevenueSourceList as SourceList,
  RevenueUnmappedCustomer as UnmappedCustomer,
  RevenueUnmappedList as UnmappedList,
  RevenueCreateSegment as CreateSegment,
  RevenueCustomerDetail as CustomerDetail,
  RevenueCustomerLink as CustomerLink,
  RevenueCustomerList as CustomerList,
  RevenueCustomerRef,
  RevenueCustomerListRow as CustomerRow,
  RevenueInvoiceRow as InvoiceRow,
  RevenuePaymentRow as PaymentRow,
  RevenueSeatsSummary as SeatsSummary,
  RevenueSegment as Segment,
  RevenueSegmentFilter as SegmentFilter,
  RevenueSegmentList as SegmentList,
  RevenueSegmentPatch as SegmentPatch,
  RevenueSubscriptionItemRow as SubscriptionItemRow,
  RevenueSubscriptionRow as SubscriptionRow,
  RevenueSourceState,
  RevenueSourceSummary,
  RevenueStatus,
  RevenueSummary,
  SummaryTiles,
  TileDefinition,
} from '@wrapt/api-client/platform';

/**
 * The page's tabs in order (mockup `revTab` for the first five, PRD-09 section 6 for the rest).
 * `1`-`8` select them; Settings is not a tab, it is under the overflow menu.
 */
export const TABS = [
  'overview',
  'movements',
  'cohorts',
  'customers',
  'cash',
  'churn',
  'metered',
  'segments',
] as const;
export type Tab = (typeof TABS)[number];

export const TAB_LABEL: Record<Tab, string> = {
  overview: 'Overview',
  movements: 'MRR movements',
  cohorts: 'Cohorts',
  customers: 'Customers',
  cash: 'Cash flow',
  churn: 'Churn',
  metered: 'Metered',
  segments: 'Segments',
};

/** The settings pages under `/revenue/settings/` (the overflow menu). */
export const SETTINGS = ['sources', 'methodology', 'overrides', 'mapping'] as const;
export type SettingsSection = (typeof SETTINGS)[number];

export const SETTINGS_LABEL: Record<SettingsSection, string> = {
  sources: 'Sources',
  methodology: 'Methodology',
  overrides: 'Overrides',
  mapping: 'Mapping',
};

/** The value of the source switcher that stands for every source. */
export const ALL_SOURCES = 'all';

/** The five movement types in the mockup's order, with their labels (`MOVEMENT_TYPES`). */
export const MOVEMENT_TYPES = [
  { key: 'new', label: 'New business' },
  { key: 'expansion', label: 'Expansion' },
  { key: 'reactivation', label: 'Reactivation' },
  { key: 'contraction', label: 'Contraction' },
  { key: 'churn', label: 'Churn' },
] as const;
export type MovementKind = (typeof MOVEMENT_TYPES)[number]['key'];
