import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { auxQueryOptions, listQueryOptions, moduleRequest } from '@/shell/sdk';
import type {
  AcceptAllResult,
  ActionItemFilters,
  ActionItemPage,
  MeetingDetail,
  MeetingFilters,
  LinkItem,
  LinksPage,
  MeetingPage,
  MeetingShares,
  PatchSeriesBody,
  SeriesDetail,
  SeriesPage,
  SeriesSummary,
  TranscriptFormat,
  PatchActionItemBody,
  PatchMeetingBody,
  RecorderRules,
  RecorderStatus,
  RetryStage,
  RunStarted,
  SearchHit,
  SearchResults,
  SkipReason,
  Transcript,
} from './types';

/*
 * Every request goes through the SDK's `moduleRequest` (the shell's transport: `Harness-Client`,
 * the CSRF header, an `Idempotency-Key` on writes, the shared 401 handling). Writes on a meeting
 * send `If-Match: "<meeting.version>"`; each answers with the meeting in full (except accept-all,
 * retry and regenerate), so the caller replaces the cached entity with it.
 */

export { meetingQuery } from './api';

const ifMatch = (version: number): string => `"${String(version)}"`;

/**
 * `project` (the slug of the current project) of a read: sent only while projects are on (the
 * caller passes `useProjectSlug()`), so nothing changes while isolation is off (ADR-0112).
 */
const withProject = (project: string | undefined): { project?: string } =>
  project === undefined ? {} : { project };

/** Meetings per page of the Calls list; "Show more" follows `next_cursor`. */
export const MEETING_LIST_LIMIT = 50;
/** Action items per page of the table. */
export const ACTION_ITEM_LIMIT = 100;
/** Lines per read of a transcript window (the server's default is 500, at most 2000). */
export const TRANSCRIPT_LIMIT = 500;

// ---------------------------------------------------------------- reads

/** `['meetings', 'list', 'meetings', {filters, cursor}]`: `GET /api/v1/meetings` (collection:meetings). */
export const meetingListQuery = (filters: MeetingFilters = {}, cursor?: string, project?: string) =>
  listQueryOptions<MeetingPage>({
    module: 'meetings',
    collection: 'meetings',
    // The rows are summaries: they merge over the full meeting, and a newer row reads it again.
    partialRows: true,
    params: { ...filters, ...(cursor === undefined ? {} : { cursor }), ...withProject(project) },
    fetch: (signal) =>
      moduleRequest<MeetingPage>('GET', '/api/v1/meetings', {
        query: {
          ...filters,
          // The API takes the flag as text.
          has_open_action_items:
            filters.has_open_action_items === undefined
              ? undefined
              : String(filters.has_open_action_items),
          limit: MEETING_LIST_LIMIT,
          cursor,
          project,
        },
        signal,
      }),
  });

/** `['meetings', 'aux', 'series-list']`: `GET /api/v1/meetings/series`, the series the viewer can see. */
export const seriesListQuery = (project?: string) =>
  auxQueryOptions<SeriesSummary[]>({
    module: 'meetings',
    name: 'series-list',
    params: { ...withProject(project) },
    fetch: async (signal) => {
      const result = await moduleRequest<SeriesPage>('GET', '/api/v1/meetings/series', {
        query: { limit: 200, project },
        signal,
      });
      if (result.data === undefined) return { ...result, data: undefined };
      return { ...result, data: result.data.items };
    },
  });

/** `['meetings', 'aux', 'series', {id}]`: `GET /api/v1/meetings/series/{id}`; its `ETag` is the version. */
export const seriesQuery = (id: string) =>
  auxQueryOptions<SeriesDetail>({
    module: 'meetings',
    name: 'series',
    params: { id },
    fetch: (signal) =>
      moduleRequest<SeriesDetail>('GET', '/api/v1/meetings/series/{id}', {
        pathParams: { id },
        signal,
      }),
  });

/** The calendar meetings still to come (the Recorder's "Next meetings"): `when=upcoming`. */
export const upcomingMeetingsQuery = (project?: string) =>
  meetingListQuery({ when: 'upcoming' }, undefined, project);

/**
 * `['meetings', 'list', 'action_items', {filters, cursor}]`: `GET /api/v1/meetings/action-items`,
 * the ones that are not tasks yet first (collection:action_items).
 */
export const actionItemsQuery = (
  filters: ActionItemFilters = {},
  cursor?: string,
  project?: string,
) =>
  listQueryOptions<ActionItemPage>({
    module: 'meetings',
    collection: 'action_items',
    params: { ...filters, ...(cursor === undefined ? {} : { cursor }), ...withProject(project) },
    fetch: (signal) =>
      moduleRequest<ActionItemPage>('GET', '/api/v1/meetings/action-items', {
        query: { ...filters, limit: ACTION_ITEM_LIMIT, cursor, project },
        signal,
      }),
  });

/** The action items not yet tasks, for the "N new" after the Action items tab. */
export const newActionItemsQuery = (project?: string) =>
  actionItemsQuery({ state: 'suggested' }, undefined, project);

export interface TranscriptWindow {
  capture?: string | undefined;
  speaker?: string | undefined;
  fromMs?: number | undefined;
  toMs?: number | undefined;
  limit?: number | undefined;
}

/** `['meetings', 'aux', 'transcript', {key, ...window}]`: `GET /api/v1/meetings/{key}/transcript`. */
export const transcriptQuery = (key: string, window: TranscriptWindow = {}) =>
  auxQueryOptions<Transcript>({
    module: 'meetings',
    name: 'transcript',
    params: { key, ...window },
    fetch: (signal) =>
      moduleRequest<Transcript>('GET', '/api/v1/meetings/{key}/transcript', {
        pathParams: { key },
        query: {
          capture: window.capture,
          speaker: window.speaker,
          from_ms: window.fromMs,
          to_ms: window.toMs,
          limit: window.limit ?? TRANSCRIPT_LIMIT,
        },
        signal,
      }),
  });

/** Hits asked of the search for the Calls list: enough for a screenful of matching meetings. */
export const MEETING_SEARCH_LIMIT = 50;

/**
 * `['meetings', 'aux', 'search', {q}]`: `GET /api/v1/search?kinds=meeting` (D23), the titles,
 * topics and transcript lines the search finds, as the hits of the `meeting` group.
 */
export const meetingSearchQuery = (q: string, project?: string) =>
  auxQueryOptions<SearchHit[]>({
    module: 'meetings',
    name: 'search',
    params: { q, ...withProject(project) },
    fetch: async (signal) => {
      const result = await moduleRequest<SearchResults>('GET', '/api/v1/search', {
        query: { q, kinds: 'meeting', limit: MEETING_SEARCH_LIMIT, group: 'kind', project },
        signal,
      });
      if (result.data === undefined) return { ...result, data: undefined };
      return {
        ...result,
        data: result.data.groups.filter((g) => g.kind === 'meeting').flatMap((g) => g.items),
      };
    },
  });

/** `['meetings', 'aux', 'companies', {q}]`: `GET /api/v1/search?kinds=company`, the Company filter's picker. */
export const companySearchQuery = (q: string) =>
  auxQueryOptions<SearchHit[]>({
    module: 'meetings',
    name: 'companies',
    params: { q },
    fetch: async (signal) => {
      const result = await moduleRequest<SearchResults>('GET', '/api/v1/search', {
        query: { q, kinds: 'company', limit: 8, group: 'kind' },
        signal,
      });
      if (result.data === undefined) return { ...result, data: undefined };
      return {
        ...result,
        data: result.data.groups.filter((g) => g.kind === 'company').flatMap((g) => g.items),
      };
    },
  });

/** `['meetings', 'aux', 'links', {key}]`: `GET /api/v1/refs/{ref}/links`, the incoming links (notes, tasks...). */
export const meetingLinksQuery = (key: string) =>
  auxQueryOptions<LinkItem[]>({
    module: 'meetings',
    name: 'links',
    params: { key },
    fetch: async (signal) => {
      const result = await moduleRequest<LinksPage>('GET', '/api/v1/refs/{ref}/links', {
        pathParams: { ref: key },
        query: { direction: 'in', limit: 200 },
        signal,
      });
      if (result.data === undefined) return { ...result, data: undefined };
      return { ...result, data: result.data.groups.flatMap((g) => g.items) };
    },
  });

/** `['meetings', 'aux', 'recorder']`: `GET /api/v1/meetings/recorder`. */
export const recorderQuery = (project?: string) =>
  auxQueryOptions<RecorderStatus>({
    module: 'meetings',
    name: 'recorder',
    ...(project === undefined ? {} : { params: { project } }),
    fetch: (signal) =>
      moduleRequest<RecorderStatus>('GET', '/api/v1/meetings/recorder', {
        query: { project },
        signal,
      }),
  });

// ---------------------------------------------------------------- writes

/** `PATCH .../{key}/summary`: replaces Granola's text with an edited version. */
export async function editSummary(
  key: string,
  markdown: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('PATCH', '/api/v1/meetings/{key}/summary', {
      pathParams: { key },
      body: { markdown },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `PATCH .../{key}/action-items/{id}`: the person's own edit of the suggested task. */
export async function editActionItem(
  key: string,
  id: string,
  body: PatchActionItemBody,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('PATCH', '/api/v1/meetings/{key}/action-items/{id}', {
      pathParams: { key, id },
      body,
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}/action-items:acceptAll`: accepts every untouched suggestion, as the caller. */
export async function acceptAllActionItems(
  key: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<AcceptAllResult> {
  return unwrap(
    await moduleRequest<AcceptAllResult>('POST', '/api/v1/meetings/{key}/action-items:acceptAll', {
      pathParams: { key },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `PATCH .../{key}/decisions/{id}`: corrects a decision's text. */
export async function editDecision(
  key: string,
  id: string,
  text: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('PATCH', '/api/v1/meetings/{key}/decisions/{id}', {
      pathParams: { key, id },
      body: { text },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}/decisions/{id}:dismiss`: with an optional reason that is kept as feedback. */
export async function dismissDecision(
  key: string,
  id: string,
  reason: string | undefined,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('POST', '/api/v1/meetings/{key}/decisions/{id}:dismiss', {
      pathParams: { key, id },
      body: reason === undefined ? {} : { reason },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `PATCH .../{key}/speakers/{id}`: renames an anonymous speaker label (the meeting owner). */
export async function renameSpeaker(
  key: string,
  id: string,
  displayName: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('PATCH', '/api/v1/meetings/{key}/speakers/{id}', {
      pathParams: { key, id },
      body: { display_name: displayName },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:skip`: "Don't import" or an objection; after the import the content is purged. */
export async function skipMeeting(
  key: string,
  reason: SkipReason,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('POST', '/api/v1/meetings/{key}:skip', {
      pathParams: { key },
      body: { reason },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:addToCrm {domain, name?}`: makes a CRM company of a suggested domain. */
export async function addToCrm(
  key: string,
  domain: string,
  name: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('POST', '/api/v1/meetings/{key}:addToCrm', {
      pathParams: { key },
      body: { domain, name },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:dismissCrmSuggestion {domain}`: "Not relevant", for good. */
export async function dismissCrmSuggestion(
  key: string,
  domain: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('POST', '/api/v1/meetings/{key}:dismissCrmSuggestion', {
      pathParams: { key },
      body: { domain },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `PATCH /meetings/series/{id}`: one or more settings; the answer is the series in full. */
export async function patchSeries(
  id: string,
  body: PatchSeriesBody,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<SeriesDetail> {
  return unwrap(
    await moduleRequest<SeriesDetail>('PATCH', '/api/v1/meetings/series/{id}', {
      pathParams: { id },
      body,
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `DELETE /meetings/{key}`: the owner or an admin; the meeting is gone (a tombstone stays). */
export async function deleteMeeting(
  key: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/meetings/{key}', {
      pathParams: { key },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** The file a Download item links to; same origin, so the session cookie goes with it. */
export const transcriptDownloadUrl = (key: string, format: TranscriptFormat): string =>
  `/api/v1/meetings/${encodeURIComponent(key)}/transcript/download?format=${format}`;

/** `POST .../{key}:unskip`: takes a skip back. */
export async function unskipMeeting(
  key: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('POST', '/api/v1/meetings/{key}:unskip', {
      pathParams: { key },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:retry {stage}`: restarts processing from a stage. */
export async function retryMeeting(
  key: string,
  stage: RetryStage = 'insights',
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunStarted> {
  return unwrap(
    await moduleRequest<RunStarted>('POST', '/api/v1/meetings/{key}:retry', {
      pathParams: { key },
      body: { stage },
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:regenerate`: the next processing generation; one key per user action. */
export async function regenerateMeeting(
  key: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunStarted> {
  return unwrap(
    await moduleRequest<RunStarted>('POST', '/api/v1/meetings/{key}:regenerate', {
      pathParams: { key },
      body: {},
      idempotencyKey,
    }),
  );
}

/** `PATCH .../{key}`: the title, the category or the visibility (the meeting owner). */
export async function updateMeeting(
  key: string,
  body: PatchMeetingBody,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingDetail> {
  return unwrap(
    await moduleRequest<MeetingDetail>('PATCH', '/api/v1/meetings/{key}', {
      pathParams: { key },
      body,
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** The admin setting behind each rule of the Recorder (the recorder reads the same keys). */
export const RULE_SETTINGS = {
  import_hosted_by_others: 'meetings.rules.import_hosted_by_others',
  opt_out_markers: 'meetings.rules.opt_out_markers',
  opt_out_action: 'meetings.rules.opt_out_action',
} as const satisfies Record<keyof RecorderRules, string>;

/** The least of a setting the write needs: its version, which the PATCH sends as `If-Match`. */
interface SettingVersion {
  version: number;
}

/**
 * Saves one rule through the admin settings API (admins only): reads the setting for its version,
 * then `PATCH /api/v1/admin/settings/{key}` with a merge patch `{value}` and that `If-Match`.
 */
export async function saveRule(
  key: string,
  value: unknown,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  const current = unwrap(
    await moduleRequest<SettingVersion>('GET', '/api/v1/admin/settings/{key}', {
      pathParams: { key },
    }),
  );
  unwrap(
    await moduleRequest<SettingVersion>('PATCH', '/api/v1/admin/settings/{key}', {
      pathParams: { key },
      body: { value },
      ifMatch: ifMatch(current.version),
      contentType: 'application/merge-patch+json',
      idempotencyKey,
    }),
  );
}

/**
 * `POST .../{key}:share {project}`: lets the members of another project read the meeting (PJ4S,
 * ADR-0112). The meeting stays in its home project. No `If-Match`: sharing is idempotent by project.
 */
export async function shareMeeting(
  key: string,
  project: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingShares> {
  return unwrap(
    await moduleRequest<MeetingShares>('POST', '/api/v1/meetings/{key}:share', {
      pathParams: { key },
      body: { project },
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:unshare {project}`: takes the share back at once; nothing is kept there. */
export async function unshareMeeting(
  key: string,
  project: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MeetingShares> {
  return unwrap(
    await moduleRequest<MeetingShares>('POST', '/api/v1/meetings/{key}:unshare', {
      pathParams: { key },
      body: { project },
      idempotencyKey,
    }),
  );
}
