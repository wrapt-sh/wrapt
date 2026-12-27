import { parseQueryKey } from '@wrapt/api-client/query';
import { buttonVariants } from '@wrapt/ui';
import { useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import type { ReactNode } from 'react';
import { EntityChip, useEntity } from '@/shell/sdk';

/*
 * The Inbox renderers of the two `meetings.*` item types (plan D15). The shell draws the severity
 * bar and the title (the `[[refs]]` in it stay as the server wrote them) and mounts a renderer,
 * handing it only the item id, under the title in place of its default meta line. So the renderer
 * reads the item from the shell's Inbox lists in the query cache, as Loops' and Threads' do.
 */

interface InboxItemLike {
  id: string;
  title?: string;
  subject_ref?: string | null;
}

const itemsOf = (data: unknown): InboxItemLike[] => {
  if (typeof data !== 'object' || data === null) return [];
  const record = data as { items?: unknown; pages?: unknown };
  if (Array.isArray(record.items)) return record.items as InboxItemLike[];
  if (Array.isArray(record.pages)) return record.pages.flatMap(itemsOf);
  return [];
};

/** The item with this id from any Inbox list the shell holds (the Inbox grid or a Home panel). */
function useInboxItem(id: string): InboxItemLike | undefined {
  const queryClient = useQueryClient();
  for (const query of queryClient.getQueryCache().findAll({
    predicate: (q) => {
      const key = parseQueryKey(q.queryKey);
      return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
    },
  })) {
    const found = itemsOf(query.state.data).find((item) => item.id === id);
    if (found) return found;
  }
  return undefined;
}

function Line({ children }: { children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-2">{children}</div>
  );
}

const stop = (event: { stopPropagation: () => void }): void => {
  event.stopPropagation();
};

/**
 * The stage that failed, in words. The server's title says which ("Insights for [[M-46]] could not
 * be generated", else "Importing the recording of [[M-46]] failed"); an item without one is the
 * import, the first stage.
 */
export const failedStage = (title: string | undefined): string =>
  /^insights\b/i.test(title ?? '') ? 'The insights step failed' : 'The import failed';

/**
 * `meetings.recording_failed`: the meeting by its title, the stage that failed and *Open meeting*.
 * A meeting that cannot be read shows the chip without a title, never an id alone as text.
 */
export function RecordingFailed({ id }: { id: string }) {
  const item = useInboxItem(id);
  const meeting = item?.subject_ref;
  const entity = useEntity(meeting ?? '');
  if (!meeting) return null;
  const title = (entity.data as { title?: string } | undefined)?.title;
  return (
    <Line>
      <EntityChip refId={meeting} title={title} />
      <span>{failedStage(item.title)}</span>
      <Link
        to="/meetings/$key"
        params={{ key: meeting }}
        className={buttonVariants({ size: 'sm' })}
        onClick={stop}
      >
        Open meeting
      </Link>
    </Line>
  );
}

/** `meetings.connect_calendar`: a prompt about the person, not a meeting; it links to Settings. */
export function ConnectCalendar() {
  return (
    <Line>
      <Link
        to="/settings/$section"
        params={{ section: 'connections' }}
        className={buttonVariants({ size: 'sm' })}
        onClick={stop}
      >
        Connect Google Calendar
      </Link>
    </Line>
  );
}
