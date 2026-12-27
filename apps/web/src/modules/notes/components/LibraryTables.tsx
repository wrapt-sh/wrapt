import { Button, cn, Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { ChevronDown, ChevronRight, Globe, Lock, Plus, Users, type LucideIcon } from 'lucide-react';
import type { ReactNode } from 'react';
import {
  PersonName,
  TableSpacer,
  TH,
  useCurrentUser,
  usePhoneLayout,
  useTableWindow,
  type TableWindowRowProps,
} from '@/shell/sdk';
import type { LibraryPageRow, LibraryRow, LibraryStatusRow } from '../library-model';
import { peopleCount, ROLE_LABEL } from '../sharing';
import type { OpenedPage, SharedNode, Space } from '../types';
import { canEdit } from './access';
import { RelativeWhen } from './format';
import { PageIcon } from './PageIcon';
import { SpaceIcon } from './SpaceIcon';

/*
 * The Library's tables (mockup `.tbl.lib-t`): one 38 px line per teamspace, 34 px per page, 44 px
 * each on a phone, which has no Access, Members, Place and Shared columns. Those are left out, not hidden: a
 * cell that spans hidden columns still makes room for them.
 */

const CELL =
  'border-b border-line px-2 py-0 align-middle group-last/row:border-b-0 group-hover/row:bg-hover max-md:h-11';
const SPACE_CELL = `h-[38px] ${CELL}`;
const PAGE_CELL = `h-[34px] ${CELL}`;
const HEAD = `${TH} px-2`;
/** A name in a table: the whole line is the target, the text is cut with an ellipsis. */
const NAME =
  'flex h-7 min-w-0 items-center gap-2 rounded-sm text-left focus-visible:outline-none focus-visible:[box-shadow:var(--ring-focus)] max-md:h-11';

function Table({
  label,
  count,
  heads,
  render,
}: {
  label: string;
  count: number;
  heads: readonly { title: string; className?: string; hidden?: boolean }[];
  render: (index: number, rowProps: TableWindowRowProps) => ReactNode;
}) {
  const rows = useTableWindow({ count, estimateSize: 34 });
  return (
    <table
      {...rows.tableProps()}
      aria-label={label}
      className="w-full table-fixed border-separate border-spacing-0 text-md"
    >
      <thead>
        <tr>
          {heads.map((head) => (
            <th key={head.title} scope="col" className={cn(HEAD, head.className)}>
              {head.hidden ? <span className="sr-only">{head.title}</span> : head.title}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {rows.entries.map((entry) =>
          entry.kind === 'spacer' ? (
            <TableSpacer key={entry.key} height={entry.height} colSpan={heads.length} />
          ) : (
            render(entry.index, rows.rowProps(entry.index))
          ),
        )}
      </tbody>
    </table>
  );
}

function Expand({ open, name, onToggle }: { open: boolean; name: string; onToggle: () => void }) {
  return (
    <button
      type="button"
      aria-expanded={open}
      aria-label={`Pages of ${name}`}
      className="inline-grid size-5 shrink-0 place-items-center rounded-[5px] text-fg-3 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent max-md:h-11 max-md:w-8"
      onClick={onToggle}
    >
      <Icon icon={open ? ChevronDown : ChevronRight} size={14} />
    </button>
  );
}

const indent = (level: number) => ({ paddingLeft: level * 22 });

/** An icon and a word: who can open a teamspace, or where a page is. */
function Place({ icon, children }: { icon: LucideIcon; children: string }) {
  return (
    <span className="flex min-w-0 items-center gap-1.5 text-fg-2">
      <span className="grid shrink-0 text-fg-3">
        <Icon icon={icon} size={14} />
      </span>
      <span className="truncate">{children}</span>
    </span>
  );
}

/** A page's name: the arrow when it has pages of its own, else its width, so names line up. */
function PageName({ row, onToggle }: { row: LibraryPageRow; onToggle: (id: string) => void }) {
  const { node } = row;
  return (
    <div className="flex min-w-0 items-center gap-1" style={indent(row.level)}>
      {row.expandable ? (
        <Expand
          open={row.open}
          name={node.title}
          onToggle={() => {
            onToggle(row.id);
          }}
        />
      ) : (
        <span className="w-5 shrink-0 max-md:w-8" />
      )}
      <Link to="/notes/$key" params={{ key: node.key }} className={NAME}>
        <PageIcon icon={node.icon} />
        <span className="truncate">{node.title}</span>
      </Link>
      {row.path !== null && (
        <span className="ml-1.5 min-w-0 truncate text-sm text-fg-3">{row.path}</span>
      )}
    </div>
  );
}

function StatusCell({ row, onRetry }: { row: LibraryStatusRow; onRetry: () => void }) {
  return (
    <div className="flex items-center gap-2 text-fg-3" style={{ paddingLeft: row.level * 22 + 24 }}>
      {row.text}
      {row.failed && (
        <Button size="sm" aria-label={`Retry: pages of ${row.failed.name}`} onClick={onRetry}>
          Retry
        </Button>
      )}
    </div>
  );
}

export function TeamspacesTable({
  rows,
  searching,
  onToggle,
  onNewPage,
  onRetry,
  writeBlock,
}: {
  rows: readonly LibraryRow[];
  searching: boolean;
  onToggle: (id: string) => void;
  onNewPage: (space: Space) => void;
  /** Reads the pages again after a teamspace's could not be loaded. */
  onRetry: () => void;
  /** Why nothing can be written now (offline, maintenance); null when it can. */
  writeBlock: string | null;
}) {
  const phone = usePhoneLayout();
  const heads = [
    { title: 'Name' },
    ...(phone
      ? []
      : [
          { title: 'Access', className: 'w-[150px]' },
          { title: 'Members', className: 'w-[150px]' },
        ]),
    { title: 'New page', className: 'w-11', hidden: true },
  ];
  return (
    <Table
      label="Teamspaces"
      count={rows.length}
      heads={heads}
      render={(index, rowProps) => {
        const row = rows[index];
        if (!row) return null;
        if (row.kind !== 'space') {
          return (
            <tr key={row.id} {...rowProps} className="group/row">
              <td colSpan={heads.length} className={PAGE_CELL}>
                {row.kind === 'status' ? (
                  <StatusCell row={row} onRetry={onRetry} />
                ) : (
                  <PageName row={row} onToggle={onToggle} />
                )}
              </td>
            </tr>
          );
        }
        const { space } = row;
        const restricted = space.kind === 'restricted';
        const writable = canEdit(space.my_role);
        const label = `New page in ${space.name}`;
        return (
          <tr key={row.id} {...rowProps} className="group/row" data-teamspace={space.name}>
            <td className={SPACE_CELL}>
              <div className="flex min-w-0 items-center gap-1">
                {/* A search decides what is open. The name is the arrow's larger target. */}
                {searching ? (
                  <span className="w-5 shrink-0 max-md:w-8" />
                ) : (
                  <Expand
                    open={row.open}
                    name={space.name}
                    onToggle={() => {
                      onToggle(row.id);
                    }}
                  />
                )}
                <button
                  type="button"
                  tabIndex={-1}
                  disabled={searching}
                  className={cn(NAME, 'font-medium')}
                  onClick={() => {
                    onToggle(row.id);
                  }}
                >
                  <SpaceIcon name={space.name} icon={space.icon} />
                  <span className="truncate">{space.name}</span>
                </button>
                {restricted && phone && (
                  <span className="shrink-0 text-fg-3" title="Restricted">
                    <Icon icon={Lock} size={14} />
                    <span className="sr-only">Restricted</span>
                  </span>
                )}
              </div>
            </td>
            {!phone && (
              <>
                <td className={SPACE_CELL}>
                  <Place icon={restricted ? Lock : Globe}>
                    {restricted ? 'Restricted' : 'Workspace'}
                  </Place>
                </td>
                <td className={cn(SPACE_CELL, 'text-fg-2')}>
                  {space.member_count ?? (restricted ? '–' : 'Everyone')}
                </td>
              </>
            )}
            <td className={cn(SPACE_CELL, 'text-right')}>
              <Button
                variant="ghost"
                size="icon-sm"
                className="text-fg-3"
                aria-label={label}
                title={
                  writeBlock ??
                  (writable ? label : 'You can read this teamspace but not change it.')
                }
                disabled={!writable || writeBlock !== null}
                onClick={() => {
                  onNewPage(space);
                }}
              >
                <Icon icon={Plus} size={14} />
              </Button>
            </td>
          </tr>
        );
      }}
    />
  );
}

/** Who shared a page, what it gives (the role, or how many people have it) and since when. */
export function SharedTable({
  rows,
  onToggle,
}: {
  rows: readonly LibraryPageRow<SharedNode>[];
  onToggle: (id: string) => void;
}) {
  const phone = usePhoneLayout();
  const me = useCurrentUser().id;
  return (
    <Table
      label="Shared pages"
      count={rows.length}
      heads={[
        { title: 'Name' },
        { title: 'Shared by', className: 'w-[150px] max-md:w-28' },
        ...(phone
          ? []
          : [
              { title: 'Access', className: 'w-[150px]' },
              { title: 'Shared', className: 'w-[150px]' },
            ]),
      ]}
      render={(index, rowProps) => {
        const row = rows[index];
        if (!row) return null;
        // A sub-page comes with the page above it and has no share of its own to tell.
        const { share, mine, role } = row.node;
        return (
          <tr key={row.id} {...rowProps} className="group/row">
            <td className={PAGE_CELL}>
              <PageName row={row} onToggle={onToggle} />
            </td>
            <td className={cn(PAGE_CELL, 'text-fg-2')}>
              {share && (
                <span className="block truncate">
                  {share.by === me ? 'You' : <PersonName userId={share.by} />}
                </span>
              )}
            </td>
            {!phone && (
              <>
                <td className={cn(PAGE_CELL, 'text-fg-2')}>
                  {share && (mine ? peopleCount(share.people) : ROLE_LABEL[role])}
                </td>
                <td className={cn(PAGE_CELL, 'whitespace-nowrap text-fg-2')}>
                  {share && <RelativeWhen iso={share.at} />}
                </td>
              </>
            )}
          </tr>
        );
      }}
    />
  );
}

export function PrivateTable({
  rows,
  onToggle,
}: {
  rows: readonly LibraryPageRow[];
  onToggle: (id: string) => void;
}) {
  return (
    <Table
      label="Private pages"
      count={rows.length}
      heads={[{ title: 'Name' }]}
      render={(index, rowProps) => {
        const row = rows[index];
        if (!row) return null;
        return (
          <tr key={row.id} {...rowProps} className="group/row">
            <td className={PAGE_CELL}>
              <PageName row={row} onToggle={onToggle} />
            </td>
          </tr>
        );
      }}
    />
  );
}

export function RecentsTable({
  rows,
  spaces,
  shared,
}: {
  rows: readonly OpenedPage[];
  spaces: ReadonlyMap<string, Space>;
  /** The keys of the pages listed under Shared. */
  shared: ReadonlySet<string>;
}) {
  const phone = usePhoneLayout();
  return (
    <Table
      label="Recent pages"
      count={rows.length}
      heads={[
        { title: 'Name' },
        ...(phone ? [] : [{ title: 'Place', className: 'w-[150px]' }]),
        { title: 'Opened', className: 'w-[150px] max-md:w-28' },
      ]}
      render={(index, rowProps) => {
        const row = rows[index];
        if (!row) return null;
        const { note } = row;
        const space = spaces.get(note.space_id);
        return (
          <tr key={note.key} {...rowProps} className="group/row">
            <td className={PAGE_CELL}>
              <Link to="/notes/$key" params={{ key: note.key }} className={NAME}>
                <PageIcon icon={note.icon} />
                <span className="truncate">{note.title}</span>
              </Link>
            </td>
            {!phone && (
              <td className={PAGE_CELL}>
                {shared.has(note.key) ? (
                  <Place icon={Users}>Shared</Place>
                ) : (
                  space && (
                    <Place icon={space.kind === 'workspace' ? Globe : Lock}>{space.name}</Place>
                  )
                )}
              </td>
            )}
            <td className={cn(PAGE_CELL, 'whitespace-nowrap text-fg-2')}>
              <RelativeWhen iso={row.opened_at} />
            </td>
          </tr>
        );
      }}
    />
  );
}
