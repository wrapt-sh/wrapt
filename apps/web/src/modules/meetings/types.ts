import type { Paths } from '@wrapt/api-client/client';

/*
 * The Meetings DTOs are the generated OpenAPI types (CC2a), read off `Paths` the way the other
 * modules do it: this file names each one once. Nothing is hand-mirrored from the Rust code.
 */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
type Ok<Op> = Op extends { responses: { 200: infer R } } ? Json<R> : never;
type Accepted<Op> = Op extends { responses: { 202: infer R } } ? Json<R> : never;
type Body<Op> = Op extends { requestBody: { content: { 'application/json': infer B } } }
  ? B
  : never;

/** `GET /meetings`: a page of list rows. */
export type MeetingPage = Ok<Paths['/api/v1/meetings']['get']>;
export type MeetingSummary = MeetingPage['items'][number];
export type MeetingKind = MeetingSummary['kind'];
export type MeetingCategory = MeetingSummary['category'];
export type MeetingPlatform = MeetingSummary['platform'];
export type InsightsState = MeetingSummary['insights_state'];
export type ImportInfo = MeetingSummary['import'];
export type DecisionReason = NonNullable<ImportInfo['reason']>;
export type RecordDecision = ImportInfo['decision'];
export type ParticipantsSummary = MeetingSummary['participants'];
export type PersonSummary = ParticipantsSummary['people'][number];

/** `GET /meetings/{key}`: the meeting in full. */
export type MeetingDetail = Ok<Paths['/api/v1/meetings/{key}']['get']>;
export type Participant = MeetingDetail['people'][number];
export type Capture = MeetingDetail['captures'][number];
export type Chapter = MeetingDetail['chapters'][number];
export type Decision = MeetingDetail['decisions'][number];
export type ActionItem = MeetingDetail['action_items'][number];
export type ActionItemState = ActionItem['state'];
export type Topic = MeetingDetail['topics'][number];
export type Summary = NonNullable<MeetingDetail['summary']>;
export type Capabilities = MeetingDetail['capabilities'];
export type PipelineStage = MeetingDetail['pipeline'][number];
export type DiscussedIn = MeetingDetail['discussed_in'][number];

/** A project as a meeting names it: its home project and the ones it is shared with (PJ4S). */
export type MeetingsProjectChip = NonNullable<MeetingDetail['project']>;
/** `POST /meetings/{key}:share` and `:unshare`: the projects it is shared with afterwards. */
export type MeetingShares = Ok<Paths['/api/v1/meetings/{key}:share']['post']>;

/** `GET /meetings/{key}/transcript`. */
export type Transcript = Ok<Paths['/api/v1/meetings/{key}/transcript']['get']>;
export type Segment = Transcript['segments'][number];
export type Speaker = Transcript['speakers'][number];

/** `GET /meetings/{key}/media`: the manifest the player needs (CC3 D5). */
export type MediaManifest = Ok<Paths['/api/v1/meetings/{key}/media']['get']>;
export type MediaPart = MediaManifest['parts'][number];

/** `GET /meetings/action-items`. */
export type ActionItemPage = Ok<Paths['/api/v1/meetings/action-items']['get']>;
export type ActionItemRow = ActionItemPage['items'][number];

/** `GET /meetings/recorder`. */
export type RecorderStatus = Ok<Paths['/api/v1/meetings/recorder']['get']>;
export type RecorderConnection = RecorderStatus['connections'][number];
export type RecorderRules = RecorderStatus['rules'];

/** `GET /meetings/series` and `/series/{id}`: the recurring meetings and their settings (M2). */
export type SeriesPage = Ok<Paths['/api/v1/meetings/series']['get']>;
export type SeriesSummary = SeriesPage['items'][number];
export type SeriesDetail = Ok<Paths['/api/v1/meetings/series/{id}']['get']>;
export type SeriesSettings = SeriesSummary['settings'];
export type SeriesImportMode = SeriesSettings['import_mode'];
export type FollowUp = NonNullable<MeetingDetail['follow_ups']>[number];
export type MeetingDraft = NonNullable<MeetingDetail['drafts']>[number];
export type TranscriptFormat = 'txt' | 'md' | 'vtt';

/** Request bodies and write results. */
export type PatchSeriesBody = Body<Paths['/api/v1/meetings/series/{id}']['patch']>;
export type PatchMeetingBody = Body<Paths['/api/v1/meetings/{key}']['patch']>;
export type PatchActionItemBody = Body<Paths['/api/v1/meetings/{key}/action-items/{id}']['patch']>;
export type SkipBody = Body<Paths['/api/v1/meetings/{key}:skip']['post']>;
export type SkipReason = SkipBody['reason'];
export type AcceptAllResult = Ok<Paths['/api/v1/meetings/{key}/action-items:acceptAll']['post']>;
export type RunStarted = Accepted<Paths['/api/v1/meetings/{key}:retry']['post']>;
export type RetryStage = 'insights' | 'topics' | 'links' | 'tasks' | 'publish';

/** The list filters of `GET /meetings` the Calls screen sends. */
export interface MeetingFilters {
  kind?: MeetingKind | undefined;
  category?: MeetingCategory | undefined;
  platform?: MeetingPlatform | undefined;
  when?: 'past' | 'upcoming' | undefined;
  participant?: string | undefined;
  company?: string | undefined;
  topic?: string | undefined;
  series?: string | undefined;
  from?: string | undefined;
  to?: string | undefined;
  language?: string | undefined;
  has_open_action_items?: boolean | undefined;
}

/** The filters of `GET /meetings/action-items`. */
export interface ActionItemFilters {
  state?: ActionItemState | undefined;
  owner?: string | undefined;
  meeting?: string | undefined;
  from?: string | undefined;
  to?: string | undefined;
}

/** `['meetings', 'entity', 'M-n']`: the detail, which carries the meeting's `key` and `version`. */
export type MeetingEntity = MeetingDetail;

/** `GET /search?kinds=meeting`: the hits of the meetings group, one per matching moment. */
export type SearchResults = Ok<Paths['/api/v1/search']['get']>;
export type SearchHit = SearchResults['groups'][number]['items'][number];

/** `GET /refs/{ref}/links`: what links to a meeting (notes, tasks, tests, threads). */
export type LinksPage = Ok<Paths['/api/v1/refs/{ref}/links']['get']>;
export type LinkItem = LinksPage['groups'][number]['items'][number];

/** A CRM company of a meeting (the detail's `companies`; the list rows carry the names only). */
export interface MeetingCompany {
  ref: string;
  name: string;
  primary: boolean;
  relationship?: MeetingCategory | null;
}
export type CrmSuggestion = NonNullable<MeetingDetail['crm_suggestions']>[number];
/**
 * The detail's `companies` are objects, but a summary row of the same version can merge over the
 * cached detail and leave the names only (the shared ledger): a bare name has no ref until the
 * detail is read again, and is shown as plain text.
 */
export const companiesOf = (meeting: MeetingDetail): MeetingCompany[] =>
  ((meeting.companies ?? []) as readonly (MeetingCompany | string)[]).map((c, i) =>
    typeof c === 'string' ? { ref: '', name: c, primary: i === 0 } : c,
  );
