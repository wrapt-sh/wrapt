import { Button, Icon, Input, Tabs, TabsList, TabsPanel, TabsTab } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { Plus, Search } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { useNoteActions } from '../actions';
import {
  LIBRARY_TABS,
  matches,
  privateRows,
  sharedRows,
  TAB_LABEL,
  teamspaceRows,
  type LibraryTab,
} from '../library-model';
import { LIBRARY_VISITS, useOpenedPages } from '../opened';
import { spacesQuery } from '../requests';
import { useSharedPages, useSpacePages } from '../tree-data';
import { isTeamspace, onlyMine, sharedNodes, sortSpaces } from '../tree-model';
import type { Space } from '../types';
import { canEdit } from './access';
import { NewSpaceDialog } from './LazyDialogs';
import { PrivateTable, RecentsTable, SharedTable, TeamspacesTable } from './LibraryTables';

/** The place of a table that has no rows: a first line in the ink colour, then the explanation. */
function Nothing({ title, children }: { title?: string; children?: ReactNode }) {
  return (
    <div className="flex flex-col items-center gap-1.5 px-4 py-14 text-center text-md text-fg-3">
      {title !== undefined && <p className="font-medium text-fg">{title}</p>}
      {children}
    </div>
  );
}

function Failed({ what, onRetry }: { what: string; onRetry: () => void }) {
  return (
    <div role="alert" className="flex flex-col items-center gap-2 px-4 py-14 text-md text-bad-ink">
      <p>Could not load {what}.</p>
      <Button size="sm" onClick={onRetry}>
        Retry
      </Button>
    </div>
  );
}

const Loading = () => (
  <p role="status" className="px-2 py-3 text-md text-fg-3">
    Loading…
  </p>
);
const NoMatch = ({ q }: { q: string }) => <Nothing>{`No pages match “${q.trim()}”.`}</Nothing>;

interface OpenRows {
  open: ReadonlySet<string>;
  toggle: (id: string) => void;
}

/** Which teamspaces and pages are open in the tables: all closed at first, kept between the tabs. */
function useOpenRows(): OpenRows {
  const [open, setOpen] = useState<ReadonlySet<string>>(() => new Set<string>());
  const toggle = (id: string) => {
    setOpen((previous) => {
      const next = new Set(previous);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  };
  return { open, toggle };
}

function TeamspacesTab({ q, open, toggle }: OpenRows & { q: string }) {
  const actions = useNoteActions();
  const searching = q.trim() !== '';
  const spaces = useQuery(spacesQuery());
  const { pages } = useSpacePages({
    shows: (space) => isTeamspace(space) && (searching || open.has(space.id)),
  });
  if (spaces.isPending) return <Loading />;
  if (spaces.isError && !spaces.data) {
    return <Failed what="the teamspaces" onRetry={() => void spaces.refetch()} />;
  }
  const teamspaces = sortSpaces(spaces.data.items).filter(isTeamspace);
  if (teamspaces.length === 0) {
    return (
      <Nothing title="No teamspaces yet.">
        <p className="max-w-[420px]">
          A teamspace holds the pages a team shares. Open it to everyone, or only to its members.
        </p>
      </Nothing>
    );
  }
  const rows = teamspaceRows({ teamspaces, pages, open, q });
  if (rows.length === 0) return <NoMatch q={q} />;
  return (
    <TeamspacesTable
      rows={rows}
      searching={searching}
      onToggle={toggle}
      onNewPage={(space: Space) => {
        actions.createPage({ space_id: space.id, title: 'Untitled' });
      }}
      onRetry={actions.refresh}
      writeBlock={actions.writeState.disabled ? (actions.writeState.label ?? '') : null}
    />
  );
}

function RecentsTab({ q }: { q: string }) {
  const { query, rows, hidden } = useOpenedPages(LIBRARY_VISITS);
  const spaces = useQuery(spacesQuery());
  const { shared } = useSharedPages({ shows: !hidden });
  if (hidden) return <Nothing>Recent pages are not kept for guests.</Nothing>;
  if (query.isPending) return <Loading />;
  if (query.isError && rows.length === 0) {
    return <Failed what="your recent pages" onRetry={() => void query.refetch()} />;
  }
  if (rows.length === 0) return <Nothing>Pages you open show up here.</Nothing>;
  const shown = rows.filter((row) => matches(row.note.title, q));
  if (shown.length === 0) return <NoMatch q={q} />;
  const byId = new Map((spaces.data?.items ?? []).map((space) => [space.id, space]));
  const given = new Set(sharedNodes(shared, spaces.data?.items ?? []).map((node) => node.key));
  return <RecentsTable rows={shown} spaces={byId} shared={given} />;
}

function SharedTab({ q, open, toggle }: OpenRows & { q: string }) {
  const { shared, query } = useSharedPages({ shows: true });
  const spaces = useQuery(spacesQuery());
  if (shared.state === 'error') {
    return <Failed what="the shared pages" onRetry={() => void query.refetch()} />;
  }
  if (shared.state === 'loading') return <Loading />;
  const nodes = sharedNodes(shared, spaces.data?.items ?? []);
  if (nodes.length === 0) {
    return (
      <Nothing title="Nothing is shared yet.">
        <p className="max-w-[420px]">
          Pages that people share with you show up here, and private pages that you share with them.
        </p>
      </Nothing>
    );
  }
  const rows = sharedRows({ nodes, open, q });
  return rows.length === 0 ? <NoMatch q={q} /> : <SharedTable rows={rows} onToggle={toggle} />;
}

function PrivateTab({ q, open, toggle }: OpenRows & { q: string }) {
  const actions = useNoteActions();
  const spaces = useQuery(spacesQuery());
  const own = spaces.data?.items.find((space) => !isTeamspace(space));
  const { pages } = useSpacePages({ shows: (space) => space.id === own?.id });
  const data = own ? pages.get(own.id) : undefined;
  const nodes = data?.state === 'ready' ? onlyMine(data.nodes) : [];
  if (spaces.isError && !spaces.data) {
    return <Failed what="your private pages" onRetry={() => void spaces.refetch()} />;
  }
  if (data?.state === 'error') {
    return <Failed what="your private pages" onRetry={actions.refresh} />;
  }
  if (spaces.isPending || (own && data?.state !== 'ready')) return <Loading />;
  if (!own || nodes.length === 0) {
    return (
      <Nothing title="No private pages yet.">
        <p className="max-w-[420px]">
          Only you can see what you write here, until you share it or move it to a teamspace.
        </p>
        {own && canEdit(own.my_role) && (
          <Button
            className="mt-2"
            disabled={actions.writeState.disabled || actions.createPending}
            title={actions.writeState.label ?? undefined}
            onClick={() => {
              actions.createPage({ space_id: own.id, title: 'Untitled' });
            }}
          >
            <Icon icon={Plus} size={16} />
            New page
          </Button>
        )}
      </Nothing>
    );
  }
  const rows = privateRows({ nodes, open, q });
  return rows.length === 0 ? <NoMatch q={q} /> : <PrivateTable rows={rows} onToggle={toggle} />;
}

/**
 * The Library (NTS-FR-07; mockup `notesLibrary`): everything the person can read, as tables. The
 * search narrows the open tab by title and stays when the tab changes; full-text search is ⌘K.
 */
export function LibraryScreen({ tab }: { tab: LibraryTab }) {
  const navigate = useNavigate();
  const guest = useCurrentUser().role === 'guest';
  const [q, setQ] = useState('');
  const [creating, setCreating] = useState(false);
  const openRows = useOpenRows();
  const label = `Search ${TAB_LABEL[tab].toLowerCase()}`;
  return (
    <div className="h-full min-w-0 bg-bg min-[860px]:overflow-y-auto">
      <div className="mx-auto w-full max-w-[1040px] px-12 pt-11 pb-16 max-md:px-3.5 max-md:pt-5 max-md:pb-10">
        <div className="flex items-center justify-between gap-3">
          <h1 className="text-[28px] leading-[1.2] font-[650] tracking-[-0.02em] max-md:text-[24px]">
            Library
          </h1>
          {!guest && (
            <Button
              onClick={() => {
                setCreating(true);
              }}
            >
              <Icon icon={Plus} size={16} />
              New teamspace
            </Button>
          )}
        </div>
        <Tabs
          value={tab}
          onValueChange={(value: unknown) => {
            const next = LIBRARY_TABS.find((t) => t === value) ?? 'teamspaces';
            void navigate({
              to: '/notes/library',
              search: next === 'teamspaces' ? {} : { tab: next },
              replace: true,
            });
          }}
        >
          <div className="mt-5 mb-2.5 flex items-center justify-between gap-3 max-md:flex-col max-md:items-stretch max-md:gap-2">
            <TabsList aria-label="Library">
              {LIBRARY_TABS.map((value) => (
                <TabsTab key={value} value={value}>
                  {TAB_LABEL[value]}
                </TabsTab>
              ))}
            </TabsList>
            <div className="relative block w-[220px] min-w-0 max-md:w-full">
              <span className="pointer-events-none absolute top-1/2 left-2.25 grid -translate-y-1/2 text-fg-3">
                <Icon icon={Search} size={14} />
              </span>
              <Input
                type="search"
                aria-label={label}
                placeholder={label}
                value={q}
                className="pl-7"
                onChange={(event) => {
                  setQ(event.currentTarget.value);
                }}
              />
            </div>
          </div>
          <TabsPanel value="teamspaces">
            <TeamspacesTab q={q} {...openRows} />
          </TabsPanel>
          <TabsPanel value="recents">
            <RecentsTab q={q} />
          </TabsPanel>
          <TabsPanel value="shared">
            <SharedTab q={q} {...openRows} />
          </TabsPanel>
          <TabsPanel value="private">
            <PrivateTab q={q} {...openRows} />
          </TabsPanel>
        </Tabs>
        {creating && (
          <NewSpaceDialog
            onClose={() => {
              setCreating(false);
            }}
          />
        )}
      </div>
    </div>
  );
}
