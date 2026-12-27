import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import { useRef, useState } from 'react';
import { guardedMutationFn } from '@/shell/sdk';
import { invalidateMeetingSeries } from '../invalidation';
import { patchSeries, seriesQuery } from '../requests';
import type { PatchSeriesBody, SeriesDetail } from '../types';

/** The settings of one series (M2). Not optimistic: the answer is the series, read again after. */
export function useSeriesWrites(id: string) {
  const queryClient = useQueryClient();
  const [pending, setPending] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const busy = useRef(false);

  const change = async (body: PatchSeriesBody): Promise<void> => {
    if (busy.current) return;
    busy.current = true;
    setPending(true);
    setNotice(null);
    try {
      const version =
        queryClient.getQueryData<SeriesDetail>(seriesQuery(id).queryKey)?.version ?? 0;
      await guardedMutationFn((idem: string) => patchSeries(id, body, version, idem))(
        newIdempotencyKey(),
      );
      await invalidateMeetingSeries();
    } catch (error) {
      const api = toApiError(error);
      await invalidateMeetingSeries();
      const detail = api.problem?.detail;
      setNotice(
        api.kind === 'version_conflict'
          ? 'Someone else changed the series first. It is up to date now; try again.'
          : typeof detail === 'string'
            ? detail
            : 'Could not change the series. Try again in a moment.',
      );
    } finally {
      busy.current = false;
      setPending(false);
    }
  };

  return { pending, notice, change };
}
