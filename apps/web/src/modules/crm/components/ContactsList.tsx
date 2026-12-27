import { toApiError } from '@wrapt/api-client/query';
import { Avatar, Button, Icon } from '@wrapt/ui';
import { Video } from 'lucide-react';
import {
  EntityChip,
  EntityLink,
  TableSpacer,
  usePeek,
  useTableWindow,
  type TableWindowRowProps,
} from '@/shell/sdk';
import { personRowsQuery } from '../api';
import { fmtDate } from '../format';
import { usePagedList } from '../hooks/usePagedList';
import { useSearchPatch } from '../hooks/useSearchPatch';
import { filterText, type CrmSearch } from '../search-params';
import type { PersonRow } from '../types';
import { ListFilter } from './ListFilter';
import { Page, Panel, TD, TH } from './ListParts';

/*
 * The Contacts list (S5), the mockup's `vCrm` `contacts` table: Name (with an avatar), Title,
 * Company as a chip, Email in mono, and the last call. The row carries the primary address, which
 * the server masks without `dc:crm.pii`; the list shows what it is given. The last call is the
 * day of the last meeting.
 */

/** The row's address: the primary one as the list returned it (masked without `dc:crm.pii`). */
function Email({ email }: { email: string | null }) {
  return email ? (
    <span className="font-mono text-[11.5px] select-all">{email}</span>
  ) : (
    <span className="text-fg-3">–</span>
  );
}

function Row({
  row,
  onOpen,
  rowProps,
}: {
  row: PersonRow;
  onOpen: (row: PersonRow, invoker: HTMLElement) => void;
  /** Windowing attributes of the row (aria-rowindex, and the measuring ref above 200 rows). */
  rowProps: TableWindowRowProps;
}) {
  const name = row.full_name ?? 'Unnamed contact';
  return (
    <tr
      {...rowProps}
      className="group/row cursor-default hover:[&>td]:bg-hover"
      data-person={row.key}
      onClick={(event) => {
        if ((event.target as HTMLElement).closest('a,button')) return;
        onOpen(row, event.currentTarget);
      }}
    >
      <td className={TD}>
        <span className="inline-flex items-center gap-2">
          <Avatar name={name} />
          <EntityLink
            refId={row.key}
            className="text-fg outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
          >
            {name}
          </EntityLink>
        </span>
      </td>
      <td className={`${TD} text-fg-2`}>{row.title ?? ''}</td>
      <td className={TD}>
        {row.company ? <EntityChip refId={row.company.key} title={row.company.name} /> : '–'}
      </td>
      <td className={TD}>
        <Email email={row.email ?? null} />
      </td>
      <td className={TD}>
        {row.last_meeting_at ? (
          <span
            title="Last meeting"
            className="inline-flex h-5.5 items-center gap-1.5 rounded-md border border-line-2 bg-surface px-1.75 text-sm"
          >
            <Icon icon={Video} size={12} className="text-fg-3" />
            {fmtDate(row.last_meeting_at)}
          </span>
        ) : (
          <span className="text-fg-3">–</span>
        )}
      </td>
    </tr>
  );
}

export function ContactsList({ search }: { search: CrmSearch }) {
  const patch = useSearchPatch();
  const peek = usePeek();
  // The Owner selector narrows the people to those whose primary company that owner has.
  const q = filterText({ owner: search.owner, q: search.q });
  const list = usePagedList(
    (cursor) => personRowsQuery({ q, sort: search.sort, limit: 50, cursor }),
    `${q ?? ''}|${search.owner ?? ''}|${search.sort ?? ''}`,
  );
  const rows = list.pages.flatMap((page) => page.items);
  const opened = rows.findIndex((row) => row.key === peek.ref);
  const win = useTableWindow({
    count: rows.length,
    estimateSize: 45,
    getItemKey: (index) => rows[index]?.key ?? index,
    ...(opened >= 0 ? { activeIndex: opened } : {}),
  });
  return (
    <Page>
      <ListFilter
        label="Filter contacts"
        value={search.q ?? ''}
        onChange={(value) => {
          patch({ q: value === '' ? undefined : value });
        }}
        error={list.isError ? `Check the filter: ${toApiError(list.error).message}` : undefined}
      />
      {list.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading contacts…
        </p>
      ) : list.isError ? null : (
        <Panel>
          <table
            {...win.tableProps()}
            aria-label="Contacts"
            className="w-full border-collapse text-[12.5px]"
          >
            <thead>
              <tr>
                <th className={TH}>Name</th>
                <th className={TH}>Title</th>
                <th className={TH}>Company</th>
                <th className={TH}>Email</th>
                <th className={TH}>Last call</th>
              </tr>
            </thead>
            <tbody>
              {win.entries.map((entry) => {
                if (entry.kind === 'spacer')
                  return <TableSpacer key={entry.key} height={entry.height} colSpan={5} />;
                const row = rows[entry.index];
                if (!row) return null;
                return (
                  <Row
                    key={row.key}
                    row={row}
                    rowProps={win.rowProps(entry.index)}
                    onOpen={(r, invoker) => {
                      void peek.open(r.key, { invoker });
                    }}
                  />
                );
              })}
            </tbody>
          </table>
        </Panel>
      )}
      {!list.isPending && !list.isError && rows.length === 0 ? (
        <p className="text-md text-fg-3">No contacts match.</p>
      ) : null}
      {list.hasMore ? (
        <div>
          <Button size="sm" onClick={list.loadMore}>
            Load more
          </Button>
        </div>
      ) : null}
    </Page>
  );
}
