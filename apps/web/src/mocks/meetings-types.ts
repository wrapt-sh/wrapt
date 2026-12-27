import type { Paths } from '@wrapt/api-client/client';

/*
 * The generated Meetings DTOs the mock serves, read off `Paths` as the module's own `types.ts`
 * does (the mocks may not import a module, shell-not-into-modules).
 */
type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
type Ok<Op> = Op extends { responses: { 200: infer R } } ? Json<R> : never;
type Accepted<Op> = Op extends { responses: { 202: infer R } } ? Json<R> : never;

export type MeetingPage = Ok<Paths['/api/v1/meetings']['get']>;
export type MeetingSummary = MeetingPage['items'][number];
export type MeetingKind = MeetingSummary['kind'];
export type MeetingCategory = MeetingSummary['category'];
export type MeetingPlatform = MeetingSummary['platform'];
export type InsightsState = MeetingSummary['insights_state'];
export type ImportInfo = MeetingSummary['import'];
export type DecisionReason = NonNullable<ImportInfo['reason']>;
export type RecordDecision = ImportInfo['decision'];
export type PersonSummary = MeetingSummary['participants']['people'][number];

export type MeetingDetail = Ok<Paths['/api/v1/meetings/{key}']['get']>;
export type Participant = MeetingDetail['people'][number];
export type Capture = MeetingDetail['captures'][number];
export type Chapter = MeetingDetail['chapters'][number];
export type Decision = MeetingDetail['decisions'][number];
export type ActionItem = MeetingDetail['action_items'][number];
export type Topic = MeetingDetail['topics'][number];

export type MeetingShares = Ok<Paths['/api/v1/meetings/{key}:share']['post']>;

export type Transcript = Ok<Paths['/api/v1/meetings/{key}/transcript']['get']>;
export type Segment = Transcript['segments'][number];
export type Speaker = Transcript['speakers'][number];

export type ActionItemRow = Ok<Paths['/api/v1/meetings/action-items']['get']>['items'][number];
export type RecorderStatus = Ok<Paths['/api/v1/meetings/recorder']['get']>;
export type AcceptAllResult = Ok<Paths['/api/v1/meetings/{key}/action-items:acceptAll']['post']>;
export type RunStarted = Accepted<Paths['/api/v1/meetings/{key}:retry']['post']>;
export type SeriesDetail = Ok<Paths['/api/v1/meetings/series/{id}']['get']>;
export type SeriesSummary = Ok<Paths['/api/v1/meetings/series']['get']>['items'][number];
export type MediaManifest = Ok<Paths['/api/v1/meetings/{key}/media']['get']>;
export type MediaTimeline = Ok<Paths['/api/v1/meetings/{key}/media/timeline.json']['get']>;
