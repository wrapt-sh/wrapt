import { ApiError } from '@wrapt/api-client/query';
import { refUrl } from '@wrapt/api-client/refs';
import { Icon } from '@wrapt/ui';
import { FileText } from 'lucide-react';
import { useEntity } from '@/shell/sdk';
import type { Note } from '../types';

// One text line of the note preset (mockup `.blocks`: 16 px / 1.62), so a loading card and a
// loaded one are the same height and the page does not jump.
const ROW = 'flex min-h-[1.62em] min-w-0 items-center gap-2 leading-[1.62]';
// The card is a link so a keyboard reaches it in a read-only page too; the editor keeps the click
// from navigating and opens the peek (`chipOpening`).
const LINK = `${ROW} rounded-sm no-underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent`;

/**
 * A sub-page block of a page body, as Notion shows it: the page's icon (its emoji, else the page
 * glyph) and its title, underlined quietly. It never shows the key. The title follows renames
 * through the entity cache and its realtime events. A link to the page (`/r/<key>`) so it is
 * focusable; inside the editor `chipOpening` stops the navigation and opens the page on click and
 * Enter.
 */
export function ChildPageCard({ noteKey }: { noteKey: string }) {
  const entity = useEntity(noteKey);
  if (entity.isError) {
    const status = entity.error instanceof ApiError ? entity.error.status : 0;
    // 404 and 403 both read as "not available" (a page you cannot see is not told apart).
    if (status === 404 || status === 403) {
      return (
        <a href={refUrl(noteKey)} className={`${LINK} text-fg-3`} data-state="unavailable">
          <Icon icon={FileText} size={16} />
          <span>Page not available</span>
        </a>
      );
    }
  }
  const note = entity.data as Pick<Note, 'title' | 'icon'> | undefined;
  if (note === undefined) {
    return (
      <a
        href={refUrl(noteKey)}
        className={`${LINK} text-fg-3`}
        data-state="loading"
        aria-busy="true"
        aria-label="Sub-page"
      >
        <span aria-hidden className="h-[0.9em] w-[0.9em] rounded-sm bg-sunken" />
        <span aria-hidden className="h-[0.9em] w-40 rounded-sm bg-sunken" />
      </a>
    );
  }
  const title = note.title.trim() === '' ? 'Untitled' : note.title;
  return (
    <a href={refUrl(noteKey)} className={`${LINK} text-fg`} data-state="ready">
      {note.icon ? (
        <span
          aria-hidden
          className="grid size-4 shrink-0 place-items-center text-[14px] leading-none"
        >
          {note.icon}
        </span>
      ) : (
        <Icon icon={FileText} size={16} className="shrink-0 text-fg-3" />
      )}
      <span className="min-w-0 truncate underline decoration-line-2 decoration-1 underline-offset-[3px]">
        {title}
      </span>
    </a>
  );
}
