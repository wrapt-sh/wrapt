/*
 * The web analytics DTOs (DT5a A9/A10), the way `crm.ts` does it: every type is the generated
 * OpenAPI schema (`components['schemas']`), nothing is mirrored by hand. They live in this package
 * because the MSW mocks and the tests read them and may not import `src/modules/**`.
 */
import type { components } from '../generated/schema.ts';

type Schemas = components['schemas'];

export type BuyingSignalRef = Schemas['BuyingSignalRef'];
export type CompanyDay = Schemas['CompanyDay'];
export type CompanyDetail = Schemas['CompanyDetail'];
export type CompanyPageViews = Schemas['CompanyPageViews'];
export type CompanyPerson = Schemas['CompanyPerson'];
export type CompanyRef = Schemas['CompanyRef'];
export type CompanyVisitRow = Schemas['CompanyVisitRow'];
export type CompanyVisits = Schemas['CompanyVisits'];
export type VisitorEvent = Schemas['VisitorEvent'];
export type VisitorPage = Schemas['VisitorPage'];
export type VisitorPerson = Schemas['VisitorPerson'];
export type VisitorSession = Schemas['VisitorSession'];
export type VisitorTouch = Schemas['VisitorTouch'];
export type VisitorView = Schemas['VisitorView'];
export type ConsentMode = Schemas['ConsentMode'];
export type CreateGoal = Schemas['CreateGoal'];
export type CreateVirtualEvent = Schemas['CreateVirtualEvent'];
export type EventDefinition = Schemas['EventDefinition'];
export type EventMatch = Schemas['EventMatch'];
export type Goal = Schemas['Goal'];
export type GoalDefinition = Schemas['GoalDefinition'];
export type GoalKind = Schemas['GoalKind'];
export type GoalList = Schemas['GoalList'];
export type HostEntry = Schemas['HostEntry'];
export type Live = Schemas['Live'];
export type LiveEvent = Schemas['LiveEvent'];
export type EventRowKind = Schemas['EventRowKind'];
export type EventsTab = Schemas['EventsTab'];
export type EventsTabEvent = Schemas['EventsTabEvent'];
export type EventsTabGoal = Schemas['EventsTabGoal'];
export type GoalMetricRef = Schemas['GoalMetricRef'];
export type MetricUsageRef = Schemas['MetricUsageRef'];
export type MatchFilter = Schemas['MatchFilter'];
export type MatchOp = Schemas['MatchOp'];
export type Overview = Schemas['Overview'];
export type PathDefinition = Schemas['PathDefinition'];
export type PropertyKind = Schemas['PropertyKind'];
export type RuleField = Schemas['RuleField'];
export type UpdateGoal = Schemas['UpdateGoal'];
export type UpdateVirtualEvent = Schemas['UpdateVirtualEvent'];
export type VirtualEvent = Schemas['VirtualEvent'];
export type VirtualEventBase = Schemas['VirtualEventBase'];
export type VirtualEventDefinition = Schemas['VirtualEventDefinition'];
export type VirtualEventList = Schemas['VirtualEventList'];
export type VirtualEventRule = Schemas['VirtualEventRule'];
export type WebConsentPolicy = Schemas['WebConsentPolicy'];
export type WebProperty = Schemas['WebProperty'];
export type WebPropertyList = Schemas['WebPropertyList'];

// The admin side (DT5a A11/A12): the analytics property admin API and the channel rules.
export type AnalyticsProperty = Schemas['Property'];
export type AnalyticsPropertyList = Schemas['PropertyList'];
export type BrowserKeyInfo = Schemas['BrowserKeyInfo'];
export type ChannelOp = Schemas['ChannelOp'];
export type ChannelPredicate = Schemas['ChannelPredicate'];
export type ChannelRule = Schemas['ChannelRule'];
export type ChannelRuleVersion = Schemas['ChannelRuleVersion'];
export type ChannelRuleVersions = Schemas['ChannelRuleVersions'];
export type ChannelRules = Schemas['ChannelRules'];
export type ConsentPolicy = Schemas['ConsentPolicy'];
export type CreateAnalyticsProperty = Schemas['CreateProperty'];
export type CreateWriteKey = Schemas['CreateWriteKey'];
export type CreatedProperty = Schemas['CreatedProperty'];
export type NewWriteKey = Schemas['NewWriteKey'];
export type SaveChannelRules = Schemas['SaveChannelRules'];
export type SetConsentPolicy = Schemas['SetConsentPolicy'];
export type SignalField = Schemas['SignalField'];
export type UpdateAnalyticsProperty = Schemas['UpdateProperty'];
export type WriteKeyInfo = Schemas['WriteKeyInfo'];
export type RebuildStatus = Schemas['RebuildStatus'];
export type SessionRebuild = Schemas['SessionRebuild'];
export type SessionRebuildList = Schemas['SessionRebuildList'];
