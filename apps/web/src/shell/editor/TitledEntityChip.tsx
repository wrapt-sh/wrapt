import { useEffect, useState } from 'react';
import { useRouter } from '@tanstack/react-router';
import { EntityChip } from '../entity/EntityChip';

/** What a chip may show of an entity the viewer can read. */
export interface ReadableRef {
  title: string;
  archived: boolean;
  /** The entity's status facet (`chip_state`), for a status glyph; `null` when it has none. */
  status: string | null;
}

/**
 * Resolves `refId` for the viewer, now (per person, at display time): what a chip may show only
 * when the answer is `active` or `archived` with a title; `null` while it loads and for anything
 * else (restricted, deleted, unavailable, failed), so a chip never shows a title the viewer may not
 * read.
 */
export function useReadableRef(refId: string): ReadableRef | null {
  const { refs } = useRouter().options.context.shell;
  const [found, setFound] = useState<(ReadableRef & { ref: string }) | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    Promise.resolve(refs.resolve(refId, { signal: controller.signal }))
      .then((resolved) => {
        if (controller.signal.aborted) return;
        const readable = resolved.state === 'active' || resolved.state === 'archived';
        setFound(
          readable && resolved.title
            ? {
                ref: refId,
                title: resolved.title,
                archived: resolved.state === 'archived',
                status: resolved.chip_state ?? null,
              }
            : null,
        );
      })
      .catch(() => {
        // A failed read leaves the bare ref; the chip is still a working link.
      });
    return () => {
      controller.abort();
    };
  }, [refs, refId]);
  return found?.ref === refId ? found : null;
}

/**
 * An entity chip for the editor: the ref first, then the entity's title once the ref has resolved
 * for the viewer, as the mockup shows linked items ("T-3 Audit: check the signup form"). The chip
 * is the bare ref while it loads and whenever the answer is anything but `active` or `archived`
 * (restricted, deleted, unavailable, failed), so it never shows a title the viewer may not read.
 */
export function TitledEntityChip({ refId }: { refId: string }) {
  const own = useReadableRef(refId);
  return (
    <EntityChip refId={refId} title={own?.title} state={own?.archived ? 'archived' : 'active'} />
  );
}
