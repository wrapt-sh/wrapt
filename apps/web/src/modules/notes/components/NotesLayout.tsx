import { useRef, useState, type ReactNode } from 'react';
import { useFillViewport, usePhoneLayout, ViewBarSlot } from '@/shell/sdk';
import { useOpenedTracking } from '../opened';
import { useSpacePages } from '../tree-data';
import { useTreeMemory } from '../tree-memory';
import { NewSpaceDialog } from './LazyDialogs';
import { Recents } from './Recents';
import { LibraryLink, NewPageButton, TrashLink } from './SidebarLinks';
import { notesSubtitle } from './subtitle';
import { Tree } from './Tree';

/**
 * The Notes frame (WK2b D4; plan notes-sidebar-library D5): the sidebar in a 250 px pane, the
 * screen beside it; under 860 px the sidebar sits above the screen. Top to bottom: New page and
 * Library, then Recents, Teamspaces and Private in one scroller, then Trash. On a phone it is a
 * strip of icons and chips, and Recents are in the Library.
 */
export function NotesLayout({
  currentKey,
  children,
}: {
  currentKey?: string | undefined;
  children: ReactNode;
}) {
  const [spaceOpen, setSpaceOpen] = useState(false);
  const frame = useRef<HTMLDivElement>(null);
  const phone = usePhoneLayout();
  useFillViewport(frame, '--notes-h');
  // Before anything reads what is open, so a teamspace remembered as closed is not fetched.
  useTreeMemory();
  useOpenedTracking(currentKey);
  // The same queries as the tree (shared cache): the count shows once every space has loaded.
  const { spaces, pages, spacesStatus } = useSpacePages();
  let count: number | undefined = spacesStatus === 'success' ? 0 : undefined;
  for (const space of spaces) {
    const data = pages.get(space.id);
    count = count === undefined || data?.state !== 'ready' ? undefined : count + data.nodes.length;
  }
  return (
    <div
      ref={frame}
      className="grid min-h-0 grid-cols-1 min-[860px]:h-(--notes-h) min-[860px]:grid-cols-[250px_minmax(0,1fr)]"
    >
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {notesSubtitle(count)}
        </p>
      </ViewBarSlot>
      <nav
        aria-label="Notes"
        className="flex min-h-0 flex-col border-b border-line bg-sunken max-md:flex-row max-md:items-center max-md:px-2 max-md:py-1 min-[860px]:border-r min-[860px]:border-b-0"
      >
        <div className="flex flex-none flex-col gap-px px-2.5 pt-2.5 pb-3 max-md:flex-row max-md:p-0">
          <NewPageButton />
          <LibraryLink />
        </div>
        <Tree
          currentKey={currentKey}
          {...(phone ? {} : { header: <Recents /> })}
          onNewTeamspace={() => {
            setSpaceOpen(true);
          }}
        />
        <div className="flex flex-none flex-col border-t border-line px-2.5 py-1.5 max-md:border-0 max-md:p-0">
          <TrashLink />
        </div>
      </nav>
      <div className="min-h-0 min-w-0">{children}</div>
      {spaceOpen && (
        <NewSpaceDialog
          onClose={() => {
            setSpaceOpen(false);
          }}
        />
      )}
    </div>
  );
}
