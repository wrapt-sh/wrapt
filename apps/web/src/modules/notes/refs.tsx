import { Icon } from '@wrapt/ui';
import { FileText } from 'lucide-react';
import { EntityChip, PersonName, useEntity, type RefComponentProps } from '@/shell/sdk';
import { placeName } from './sharing';
import type { Note } from './types';
import { When } from './components/format';

/** The chip's glyph: the notes icon (a page has no status). */
export function NoteChipIcon() {
  return <Icon icon={FileText} size={12} />;
}

/**
 * The note behind a ref, from the entity query only. The hover card and the peek never request the
 * content (WK2b D7). A cached tree or recent-list row is the query's placeholder and
 * lacks the space, breadcrumbs and attached refs, so it waits for the full page, as `NoteScreen`
 * does.
 */
function useNote(refId: string): { note: Note | undefined; failed: boolean } {
  const query = useEntity(refId);
  const note = query.isPlaceholderData ? undefined : (query.data as Note | undefined);
  return { note, failed: query.isError };
}

/** The title, the space with its breadcrumbs, the owner, the edited time and the attached refs. */
function NoteSummary({ note, peek }: { note: Note; peek: boolean }) {
  const trail = [placeName(note), ...note.breadcrumbs.map((b) => b.title)].join(' › ');
  return (
    <div className={peek ? 'flex flex-col gap-3' : 'flex flex-col gap-1.5'}>
      <p className="text-md font-medium">
        {note.icon !== null && note.icon !== '' && (
          <span aria-hidden="true" className="mr-1.5">
            {note.icon}
          </span>
        )}
        {note.title}
      </p>
      <p className="truncate text-sm text-fg-2">{trail}</p>
      <p className="text-sm text-fg-2">
        Owner <PersonName userId={note.owner_id} /> · Edited <When iso={note.updated_at} />
      </p>
      {note.attached.length > 0 && (
        <ul className="m-0 flex list-none flex-wrap gap-1.5 p-0" aria-label="Attached to">
          {note.attached.map((a) => (
            <li key={a.ref}>
              <EntityChip refId={a.ref} title={a.title ?? undefined} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** The peek body (the drawer's header has the ref and "Open full page"). */
export function NotePeek({ refId }: RefComponentProps) {
  const { note, failed } = useNote(refId);
  if (failed) return <p className="text-md text-fg-2">Could not load this page.</p>;
  if (!note) return <p className="text-md text-fg-2">Loading…</p>;
  return <NoteSummary note={note} peek />;
}

/** The hover card body. */
export function NoteHoverCard({ refId }: RefComponentProps) {
  const { note, failed } = useNote(refId);
  if (failed) return <p className="text-sm text-fg-2">Could not load this page.</p>;
  if (!note) return <p className="text-sm text-fg-2">Loading…</p>;
  return <NoteSummary note={note} peek={false} />;
}
