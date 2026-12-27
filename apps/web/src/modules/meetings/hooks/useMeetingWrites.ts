import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { guardedMutationFn } from '@/shell/sdk';
import { invalidateMeetingWrite } from '../invalidation';
import {
  acceptAllActionItems,
  addToCrm,
  deleteMeeting,
  dismissCrmSuggestion,
  editSummary,
  meetingQuery,
  regenerateMeeting,
  renameSpeaker,
  retryMeeting,
  shareMeeting,
  skipMeeting,
  unshareMeeting,
  unskipMeeting,
  updateMeeting,
} from '../requests';
import type { MeetingDetail, SkipReason } from '../types';

/** A message about the last write: shown under the title, dismissible. */
export interface Notice {
  title: string;
  text: string;
}

export type WriteResult = 'ok' | 'conflict' | 'failed';

/** A write answers with the meeting in full, or (retry, regenerate) with the run it started. */
const isMeeting = (value: unknown): value is MeetingDetail =>
  typeof value === 'object' && value !== null && 'capabilities' in value;

const detailOf = (error: unknown): string | undefined => {
  const detail = toApiError(error).problem?.detail;
  return typeof detail === 'string' ? detail : undefined;
};

/**
 * The writes of one meeting (D23). Not optimistic: a write that answers with the meeting puts it in
 * the cache, then the lists and the meeting are read again. Writes send the meeting's latest
 * version from the cache at send time; a 412 reads the meeting again and says it changed. Every
 * action sends its own `Idempotency-Key`.
 */
export function useMeetingWrites(key: string) {
  const queryClient = useQueryClient();
  const [pending, setPending] = useState(0);
  const [notice, setNotice] = useState<Notice | null>(null);
  const busy = useRef(false);

  const version = (): number =>
    queryClient.getQueryData<MeetingDetail>(meetingQuery(key).queryKey)?.version ?? 0;

  /** Runs one write; the notice says why it failed. */
  async function perform(
    what: string,
    fn: (idempotencyKey: string) => Promise<unknown>,
    /** For a write that removes the meeting: leave its page before anything is read again. */
    gone?: () => Promise<void>,
    /** For a write that changes who sees the meeting: the series are read again too. */
    visibility = false,
  ): Promise<WriteResult> {
    if (busy.current) return 'failed';
    busy.current = true;
    setPending((n) => n + 1);
    setNotice(null);
    try {
      const result = await guardedMutationFn(fn)(newIdempotencyKey());
      if (isMeeting(result)) queryClient.setQueryData(meetingQuery(key).queryKey, result);
      if (gone) {
        await gone();
        queryClient.removeQueries({ queryKey: meetingQuery(key).queryKey });
      }
      await invalidateMeetingWrite(key, { visibility });
      return 'ok';
    } catch (error) {
      const api = toApiError(error);
      await invalidateMeetingWrite(key, { visibility });
      if (api.kind === 'version_conflict') {
        setNotice({
          title: 'This meeting changed',
          text: 'Someone else changed it first. It is up to date now; check it, then try again.',
        });
        return 'conflict';
      }
      setNotice({
        title: `Could not ${what}`,
        text: detailOf(error) ?? 'Try again in a moment.',
      });
      return 'failed';
    } finally {
      busy.current = false;
      setPending((n) => n - 1);
    }
  }

  return {
    pending: pending > 0,
    notice,
    dismiss: () => {
      setNotice(null);
    },
    skip: (reason: SkipReason) =>
      perform('skip the import', (idem) => skipMeeting(key, reason, version(), idem)),
    unskip: () => perform('take the skip back', (idem) => unskipMeeting(key, version(), idem)),
    retry: () => perform('retry the insights', (idem) => retryMeeting(key, 'insights', idem)),
    regenerate: () => perform('regenerate the insights', (idem) => regenerateMeeting(key, idem)),
    /** Deletes the meeting; `leave` takes the person off its page once it is gone. */
    remove: (leave: () => Promise<void>) =>
      perform('delete the meeting', (idem) => deleteMeeting(key, version(), idem), leave, true),
    setVisibility: (visibility: 'standard' | 'private') =>
      perform(
        'change who can see the meeting',
        (idem) => updateMeeting(key, { visibility }, version(), idem),
        undefined,
        true,
      ),
    renameSpeaker: (speakerId: string, name: string) =>
      perform('rename the speaker', (idem) => renameSpeaker(key, speakerId, name, version(), idem)),
    acceptAll: () =>
      perform('accept the action items', (idem) => acceptAllActionItems(key, version(), idem)),
    addToCrm: (domain: string, name: string) =>
      perform('add the company to the CRM', (idem) => addToCrm(key, domain, name, version(), idem)),
    dismissCrm: (domain: string) =>
      perform('dismiss the suggestion', (idem) =>
        dismissCrmSuggestion(key, domain, version(), idem),
      ),
    /** Lets the members of `project` (a slug) read the meeting; it stays in its home project. */
    share: (project: string) =>
      perform('share the meeting', (idem) => shareMeeting(key, project, idem), undefined, true),
    unshare: (project: string) =>
      perform(
        'stop sharing the meeting',
        (idem) => unshareMeeting(key, project, idem),
        undefined,
        true,
      ),
    /** `basedOn` is the version the draft started from; without it the latest cached one is sent. */
    saveSummary: (markdown: string, basedOn?: number) =>
      perform('save the summary', (idem) => editSummary(key, markdown, basedOn ?? version(), idem)),
  };
}

export type MeetingWrites = ReturnType<typeof useMeetingWrites>;
