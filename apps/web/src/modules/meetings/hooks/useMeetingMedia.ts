import { useQuery } from '@tanstack/react-query';
import { useEffect } from 'react';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';
import type { MediaManifest } from '../types';

/**
 * `['meetings', 'aux', 'media', {key}]`: `GET /api/v1/meetings/{key}/media`. The manifest carries
 * playback grants that expire (`expires_at`), so it is never served stale for long.
 */
export const mediaManifestQuery = (key: string) =>
  auxQueryOptions<MediaManifest>({
    module: 'meetings',
    name: 'media',
    params: { key },
    fetch: (signal) =>
      moduleRequest<MediaManifest>('GET', '/api/v1/meetings/{key}/media', {
        pathParams: { key },
        signal,
      }),
  });

export interface MeetingMedia {
  manifest: MediaManifest | undefined;
  loading: boolean;
  failed: boolean;
  /** The manifest is there but nothing can be played yet: the packaging has not finished. */
  processing: boolean;
  retry: () => void;
  /** Reads the manifest again now (fresh grants); `undefined` when that failed. */
  refetch: () => Promise<MediaManifest | undefined>;
}

/** The grants are read again this long before the manifest says they expire (ADR-0024). */
export const REFRESH_LEAD_MS = 60_000;

/** How long until the manifest should be read again, or `undefined` when it never expires. */
export function refetchDelay(
  expiresAt: string | null | undefined,
  now: number,
): number | undefined {
  if (!expiresAt) return undefined;
  const at = Date.parse(expiresAt);
  return Number.isNaN(at) ? undefined : Math.max(0, at - REFRESH_LEAD_MS - now);
}

/** The manifest of a meeting with a recording, read when `enabled`. */
export function useMeetingMedia(key: string, enabled: boolean): MeetingMedia {
  const query = useQuery({
    ...mediaManifestQuery(key),
    enabled,
    // The grants inside last 4 h; a refetch with new tokens would restart the source, so the
    // manifest is kept for a long visit and read again only while packaging is unfinished.
    staleTime: 30 * 60_000,
    refetchOnWindowFocus: false,
    refetchInterval: (q) => {
      const data = q.state.data;
      return data && (data.parts.length === 0 || data.status.video === 'processing') ? 5000 : false;
    },
  });
  const manifest = query.data;
  const expiresAt = manifest?.expires_at;
  const refetchQuery = query.refetch;
  // Fresh grants shortly before the old ones expire; the player swaps its sources and resumes.
  useEffect(() => {
    const delay = refetchDelay(expiresAt, Date.now());
    if (delay === undefined) return;
    const id = window.setTimeout(() => {
      void refetchQuery();
    }, delay);
    return () => {
      window.clearTimeout(id);
    };
  }, [expiresAt, refetchQuery]);
  return {
    manifest,
    loading: enabled && query.isPending,
    failed: query.isError,
    processing:
      manifest !== undefined &&
      (manifest.parts.length === 0 || manifest.status.video === 'processing'),
    retry: () => {
      void query.refetch();
    },
    refetch: async () => (await refetchQuery()).data,
  };
}
