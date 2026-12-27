import { Button } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { RECENT_ROWS, RECENT_VISITS, useOpenedPages } from '../opened';
import { PageIcon } from './PageIcon';

/** One line of the sidebar that is a link: 29 px, the page rows' looks (mockup `button.pg`). */
export const SIDEBAR_LINK =
  'flex h-[29px] min-w-0 items-center gap-2 rounded-sm px-2 text-md text-fg-2 hover:bg-hover hover:text-fg focus-visible:outline-none focus-visible:[box-shadow:var(--ring-focus)]';

/**
 * The sidebar's Recents (NTS-FR-08; mockup `.nsb-rec`): the five pages the person opened last and
 * "View all". Only her own: guests have none, and then the section is not there.
 */
export function Recents() {
  const { query, rows, hidden } = useOpenedPages(RECENT_VISITS);
  if (hidden) return null;
  const shown = rows.slice(0, RECENT_ROWS);
  return (
    <section aria-label="Recents" className="flex flex-col gap-px pb-3.5">
      <h2 className="mb-0.5 flex h-[22px] items-center px-2 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
        Recents
      </h2>
      {query.isPending ? (
        <p className="px-2 py-1 text-sm text-fg-3">Loading…</p>
      ) : query.isError && shown.length === 0 ? (
        <p role="alert" className="flex items-center gap-2 px-2 py-1 text-sm text-bad-ink">
          Could not load your recent pages.
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry
          </Button>
        </p>
      ) : shown.length === 0 ? (
        <p className="px-2 py-1 text-sm text-fg-3">Pages you open show up here.</p>
      ) : (
        <>
          <ul className="flex flex-col gap-px">
            {shown.map(({ note }) => (
              <li key={note.key}>
                <Link to="/notes/$key" params={{ key: note.key }} className={SIDEBAR_LINK}>
                  <PageIcon icon={note.icon} />
                  <span className="min-w-0 truncate">{note.title}</span>
                </Link>
              </li>
            ))}
          </ul>
          <Link
            to="/notes/library"
            search={{ tab: 'recents' }}
            className={`${SIDEBAR_LINK} text-fg-3`}
          >
            View all
          </Link>
        </>
      )}
    </section>
  );
}
