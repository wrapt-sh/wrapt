import type { QueryClient, QueryKey } from '@tanstack/react-query';
import type { ModuleRegistry } from '@/shell/registry';
import type { Viewer } from '@/shell/gating';

/**
 * The manifest `prefetch` slot (ADR-0021 §1): starts `queryClient.query` (the non-deprecated `prefetchQuery`) for every entry of the
 * modules the viewer can see. It runs after the realtime step, so the realtime bridge already
 * covers the prefetched topics. Fire and forget: first render never waits for it, and a failing
 * prefetch (or a manifest entry that throws) is swallowed; the screen fetches it again.
 */
export function startManifestPrefetch(
  queryClient: QueryClient,
  registry: ModuleRegistry,
  viewer: Viewer,
): void {
  for (const manifest of registry.visibleModules(viewer)) {
    for (const options of manifest.prefetch ?? []) {
      const queryKey = options.queryKey as QueryKey | undefined;
      if (!queryKey) continue; // the manifest rule requires a key; nothing to fetch without one
      try {
        void queryClient.query({ ...options, queryKey }).catch(() => undefined);
      } catch {
        // A broken entry must not break boot.
      }
    }
  }
}
