import type { EditorHostServices, RefSuggestion } from '@wrapt/editor';
import { refUrl } from '@wrapt/api-client/refs';
import { useRouter } from '@tanstack/react-router';
import { createElement, useMemo } from 'react';
import { TitledEntityChip } from './TitledEntityChip';
import { EntityChip } from '../entity/EntityChip';
import { usePeek } from '../peek/usePeek';
import { useIsRefPluginOff } from '../plugins/ref-plugins';

/** Suggestions per `[[` search, all kinds (D5). */
const REF_LIMIT = 8;

function isAborted(signal: AbortSignal): boolean {
  return signal.aborted;
}

function abortError(signal: AbortSignal): unknown {
  return signal.reason as unknown;
}

/**
 * The editor's host services (ADR-0027 "injected by the shell SDK"): ref search through the shell's
 * `SearchProvider`, chips, peek and page navigation. A module adds `uploadFile` and `fileUrl`
 * itself: `{ ...useEditorServices(), uploadFile, fileUrl }`. The object is stable across renders.
 */
export function useEditorServices(): EditorHostServices {
  const router = useRouter();
  // The router context, as UI3's components do: the SDK must not import `services.ts` statically.
  const { search } = router.options.context.shell;
  const { open } = usePeek();
  // A ref of a plugin that is not enabled (MET with Product Analytics off, PL7) opens nothing.
  const off = useIsRefPluginOff();
  return useMemo<EditorHostServices>(
    () => ({
      async searchRefs(q, signal) {
        if (signal.aborted) throw abortError(signal);
        const response = await search.search(q, { limit: REF_LIMIT, signal });
        // A provider that ignores the signal must not deliver stale hits.
        if (isAborted(signal)) throw abortError(signal);
        return response.groups.flatMap((group) =>
          group.items.map((item): RefSuggestion => ({
            ref: item.ref,
            title: item.title,
            kind: item.kind,
          })),
        );
      },
      async searchPeople(q, signal) {
        // Lazy, as the SDK's `searchPeople`: the directory cache loads with the first `@`.
        const { searchPeople } = await import('../people/search');
        return searchPeople(q, signal);
      },
      renderChip: (ref) => createElement(TitledEntityChip, { refId: ref }),
      renderEmbed: (ref) => createElement(EntityChip, { refId: ref }),
      openRef(ref, mode) {
        if (off(ref)) return;
        if (mode === 'peek') void open(ref);
        else void router.navigate({ href: refUrl(ref) } as never);
      },
    }),
    [search, router, open, off],
  );
}
