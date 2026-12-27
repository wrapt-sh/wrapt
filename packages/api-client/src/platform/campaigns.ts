/*
 * The Campaigns DTOs (CM2), the way `crm.ts` and `boards.ts` do it: every type is the generated
 * OpenAPI schema (`components['schemas']`), nothing is mirrored by hand. They live in this package
 * because the MSW mocks and the tests read them and may not import `src/modules/**`. Names that
 * the other modules of this barrel also use carry a `Campaign` prefix.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type Campaign = Schemas['Campaign'];
export type CampaignBurn = Schemas['Burn'];
export type CampaignCondition = Schemas['Condition'];
export type CampaignCloseRequest = Schemas['CloseCampaign'];
export type CampaignCorrectVerdict = Schemas['CorrectVerdict'];
export type CampaignNewVerdict = Schemas['NewVerdict'];
export type CampaignCreate = Schemas['CreateCampaign'];
export type CampaignDecision = Schemas['CampaignDecision'];
export type CampaignDirection = Schemas['CampaignDirection'];
export type CampaignFilter = Schemas['Filter'];
export type CampaignGoal = Schemas['CampaignGoal'];
export type CampaignGoalModel = Schemas['GoalModel'];
export type CampaignGoalSuggestion = Schemas['GoalSuggestion'];
export type CampaignGroup = Schemas['Group_Campaign'];
export type CampaignGroupedPage = Schemas['GroupedPage_Campaign'];
export type CampaignLink = Schemas['CampaignLink'];
export type CampaignLinkKind = Schemas['LinkKind'];
export type CampaignMoney = Schemas['Money'];
export type CampaignNewLinkResult = Schemas['NewLinkResult'];
export type CampaignNewSpend = Schemas['NewSpend'];
export type CampaignNewTask = Schemas['NewCampaignTask'];
export type CampaignNewTrackedLink = Schemas['NewTrackedLink'];
export type CampaignPage = Schemas['Page_Campaign'];
export type CampaignPatch = Schemas['CampaignPatch'];
export type CampaignPause = Schemas['PauseCampaign'];
export type CampaignProposed = Schemas['Proposed'];
export type CampaignQueryRequest = Schemas['QueryRequest'];
export type CampaignReadoutWindow = Schemas['ReadoutWindow'];
export type CampaignReopen = Schemas['ReopenCampaign'];
export type CampaignSetGoal = Schemas['SetGoal'];
export type CampaignSpendEntry = Schemas['SpendEntry'];
export type CampaignSpendPatch = Schemas['SpendPatch'];
export type CampaignSpendSummary = Schemas['SpendSummary'];
export type CampaignStatus = Schemas['CampaignStatus'];
export type CampaignStop = Schemas['StopCampaign'];
export type CampaignStopInfo = Schemas['StopInfo'];
export type CampaignStopReason = Schemas['CampaignStopReason'];
export type CampaignTaskCreated = Schemas['CampaignTaskCreated'];
export type CampaignTaskIndexRow = Schemas['TaskIndexRow'];
export type CampaignTaskMode = Schemas['CampaignTaskMode'];
export type CampaignTemplate = Schemas['CampaignTemplateEditable'];
export type CampaignTrackedLink = Schemas['TrackedLink'];
export type CampaignType = Schemas['CampaignType'];
export type CampaignUserRef = Schemas['UserRef'];
export type CampaignUtmRequest = Schemas['UtmRequest'];
export type CampaignUtmResult = Schemas['UtmResult'];
export type CampaignVerdict = Schemas['CampaignVerdict'];
export type CampaignVisibility = Schemas['CampaignVisibility'];
export type CampaignWindowKey = Schemas['WindowKey'];
export type CampaignWindowState = Schemas['WindowState'];

// ---- partners (CM4) ----------------------------------------------------------------------

export type CampaignPartner = Schemas['Partner'];
export type CampaignPartnerAccess = Schemas['Access'];
export type CampaignPartnerAccessInput = Schemas['AccessInput'];
export type CampaignPartnerAccessKind = Schemas['PartnerAccessKind'];
export type CampaignPartnerAccessProposal = Schemas['AccessProposal'];
export type CampaignPartnerCompanyRef = Schemas['PartnerCompanyRef'];
export type CampaignPartnerDeliverable = Schemas['Deliverable'];
export type CampaignPartnerDeliverableInput = Schemas['DeliverableInput'];
export type CampaignPartnerDeliverableKind = Schemas['DeliverableKind'];
export type CampaignPartnerDeliverableStatus = Schemas['DeliverableStatus'];
export type CampaignPartnerDetail = Schemas['PartnerDetail'];
export type CampaignPartnerEvent = Schemas['PartnerEvent'];
export type CampaignPartnerEventKind = Schemas['PartnerEventKind'];
export type CampaignPartnerFeedback = Schemas['PartnerFeedback'];
export type CampaignPartnerLink = Schemas['PartnerLink'];
export type CampaignPartnerLinkResult = Schemas['PartnerLinkResult'];
export type CampaignPartnerPage = Schemas['Page_Partner'];
export type CampaignPartnerPatch = Schemas['PartnerPatch'];
export type CampaignPartnerPersonRef = Schemas['PartnerPersonRef'];
export type CampaignPartnerReach = Schemas['Reach'];
export type CampaignPartnerStage = Schemas['PartnerStage'];
export type CampaignPartnerTraffic = Schemas['PartnerTraffic'];
export type CampaignNewPartner = Schemas['NewPartner'];
export type CampaignNewPartnerLink = Schemas['NewPartnerLink'];
export type CampaignNewPartnerPerson = Schemas['NewPartnerPerson'];
export type CampaignNewFeedback = Schemas['NewFeedback'];
export type CampaignFeedbackToTask = Schemas['FeedbackToTask'];
/** The generated `MoveBody` names the Tasks move; the partner move body is `MoveStage`. */
export type CampaignMoveStage = Schemas['MoveStage'];

// ---- V1 (CM7a): currency, calendar, portfolio, attendee import, holdout, template editor ----

export type CampaignAttendeeImport = Schemas['CampaignAttendeeImport'];
export type CampaignAttendeeInvalid = Schemas['CampaignAttendeeInvalid'];
export type CampaignAttendeeInvalidReason = Schemas['CampaignAttendeeInvalidReason'];
export type CampaignAttendeeLinked = Schemas['CampaignAttendeePerson'];
export type CampaignAttendeeSuggested = Schemas['CampaignAttendeeSuggestion'];
export type CampaignCalendar = Schemas['CampaignCalendar'];
export type CampaignCalendarItem = Schemas['CampaignCalendarItem'];
export type CampaignCalendarMarker = Schemas['CampaignCalendarMarker'];
export type CampaignCalendarMarkerKind = Schemas['CampaignMarkerKind'];
export type CampaignCalendarPin = Schemas['CampaignCalendarPin'];
export type CampaignCalendarPinKind = Schemas['CampaignPinKind'];
export type CampaignChangeCurrency = Schemas['CampaignChangeCurrency'];
export type CampaignCurrency = Schemas['CampaignCurrency'];
export type CampaignExperiment = Schemas['CampaignExperiment'];
export type CampaignExperimentAb = Schemas['CampaignExperimentRef'];
export type CampaignExperimentLift = Schemas['CampaignLift'];
export type CampaignLiftUnavailable = Schemas['CampaignLiftUnavailable'];
export type CampaignHoldout = Schemas['CampaignHoldout'];
export type CampaignImportAttendees = Schemas['CampaignImportAttendees'];
export type CampaignOtherCurrencyCampaign = Schemas['CampaignOtherCurrencyBudget'];
export type CampaignOtherCurrencyRows = Schemas['CampaignOtherCurrencyRows'];
export type CampaignOtherCurrencySpend = Schemas['CampaignOtherCurrencySpend'];
export type CampaignPortfolio = Schemas['CampaignPortfolio'];
export type CampaignPortfolioFigures = Schemas['CampaignPortfolioFigures'];
export type CampaignPortfolioGroup = Schemas['CampaignPortfolioGroup'];
export type CampaignPortfolioRow = Schemas['CampaignPortfolioRow'];
export type CampaignSetExperiment = Schemas['CampaignSetExperiment'];
export type CampaignTemplateEditable = Schemas['CampaignTemplateEditable'];
export type CampaignTemplateGoalSuggestion = Schemas['CampaignTemplateGoal'];
export type CampaignTemplateInput = Schemas['CampaignTemplateInput'];
export type CampaignTemplatePatch = Schemas['CampaignTemplatePatch'];

// CM6d: the ad-spend import (ADR-0108).
export type CampaignAdAccount = Schemas['AdAccount'];
export type CampaignAdAccountList = Schemas['AdAccountList'];
export type CampaignAdAccountPatch = Schemas['AdAccountPatch'];
export type CampaignAdConnector = Schemas['AdConnectorInfo'];
export type CampaignAdConnectorList = Schemas['AdConnectorList'];
export type CampaignAdImportRun = Schemas['AdImportRun'];
export type CampaignAdImportRunList = Schemas['AdImportRunList'];
export type CampaignAdObject = Schemas['AdObject'];
export type CampaignAdObjectList = Schemas['AdObjectList'];
export type CampaignAdObjectPatch = Schemas['AdObjectPatch'];
export type CampaignAdObjectSuggestion = Schemas['AdObjectSuggestion'];
export type CampaignAdResync = Schemas['AdResync'];
export type CampaignAdUnattributed = Schemas['AdUnattributed'];
export type CampaignAdUnattributedList = Schemas['AdUnattributedList'];
export type CampaignImportSummary = Schemas['CampaignImport'];
export type CampaignImportOverlap = Schemas['ImportOverlap'];
export type CampaignImportReach = Schemas['ImportReach'];
export type CampaignImportSource = Schemas['ImportSource'];
