/*
 * The Revenue DTOs (DT7c-b S1), the way `crm.ts` and `web.ts` do it: every type is the generated
 * OpenAPI schema (`components['schemas']`), nothing is mirrored by hand. They live in this package
 * because the MSW mocks and the tests read them and may not import `src/modules/**`.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type BuildFailure = Schemas['BuildFailure'];
export type BuildKind = Schemas['BuildKind'];
export type BuildStatus = Schemas['BuildStatus'];
export type BuildSummary = Schemas['BuildSummary'];
export type RevenueSourceList = Schemas['SourceList'];
export type RevenueSourceState = Schemas['SourceState'];
export type RevenueSourceSummary = Schemas['SourceSummary'];
export type RevenueStatus = Schemas['RevenueStatus'];

export type CashDay = Schemas['CashDay'];
export type CashWindow = Schemas['CashWindow'];
export type CashflowReport = Schemas['CashflowReport'];
export type CompanyChip = Schemas['CompanyChip'];
export type CustomerRef = Schemas['CustomerRef'];
export type Granularity = Schemas['Granularity'];
export type MovementBucket = Schemas['MovementBucket'];
export type MovementList = Schemas['MovementList'];
export type MovementRow = Schemas['MovementRow'];
export type MovementSeries = Schemas['MovementSeries'];
export type MrrPoint = Schemas['MrrPoint'];
export type MrrSeries = Schemas['MrrSeries'];
export type PrepaymentRow = Schemas['PrepaymentRow'];
export type RevenueSummary = Schemas['RevenueSummary'];
export type SummaryTiles = Schemas['SummaryTiles'];
export type TileDefinition = Schemas['TileDefinition'];

export type ChurnBucket = Schemas['ChurnBucket'];
export type ChurnReport = Schemas['ChurnReport'];
export type CohortCell = Schemas['CohortCell'];
export type CohortMode = Schemas['CohortMode'];
export type CohortPeriod = Schemas['CohortPeriod'];
export type CohortRow = Schemas['RevenueCohortRow'];
export type CohortMatrix = Schemas['CohortMatrix'];
export type MeteredReport = Schemas['MeteredReport'];
export type MeteredRow = Schemas['MeteredRow'];

export type CreateSegment = Schemas['CreateSegment'];
export type CustomerDetail = Schemas['CustomerDetail'];
export type CustomerLink = Schemas['CustomerLink'];
export type CustomerList = Schemas['CustomerList'];
export type CustomerRow = Schemas['CustomerRow'];
export type InvoiceRow = Schemas['InvoiceRow'];
export type PaymentRow = Schemas['PaymentRow'];
export type SeatsSummary = Schemas['SeatsSummary'];
export type Segment = Schemas['Segment'];
export type SegmentFilter = Schemas['SegmentFilter'];
export type SegmentList = Schemas['SegmentList'];
export type SegmentPatch = Schemas['SegmentPatch'];
export type SubscriptionItemRow = Schemas['SubscriptionItemRow'];
export type SubscriptionRow = Schemas['SubscriptionRow'];

export type BackfillSource = Schemas['BackfillSource'];
export type CreateExclusion = Schemas['CreateExclusion'];
export type CreateMrrOverride = Schemas['CreateMrrOverride'];
export type CreatePriceOverride = Schemas['CreatePriceOverride'];
export type Exclusion = Schemas['Exclusion'];
export type ExclusionList = Schemas['ExclusionList'];
export type LinkCustomer = Schemas['LinkCustomer'];
export type LinkResult = Schemas['LinkResult'];
export type LinkSuggestion = Schemas['LinkSuggestion'];
export type Methodology = Schemas['Methodology'];
export type MethodologyChange = Schemas['MethodologyChange'];
export type MethodologyVar = Schemas['MethodologyVar'];
export type MrrOverride = Schemas['MrrOverride'];
export type MrrOverrideList = Schemas['MrrOverrideList'];
export type PauseSource = Schemas['PauseSource'];
export type PriceOverride = Schemas['PriceOverride'];
export type PriceOverrideList = Schemas['PriceOverrideList'];
export type RecordMethodologyChange = Schemas['RecordMethodologyChange'];
export type ReplaySource = Schemas['ReplaySource'];
export type SeatSettings = Schemas['SeatSettings'];
export type SeatSettingsPatch = Schemas['SeatSettingsPatch'];
export type UnmappedCustomer = Schemas['UnmappedCustomer'];
export type UnmappedList = Schemas['UnmappedList'];
export type AcceptSuggestion = Schemas['RevenueAcceptSuggestion'];
