import {
  Button,
  Icon,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { Plus } from 'lucide-react';
import { useMemo, useState, type ReactNode } from 'react';
import { useAllPeople, ViewBarSlot } from '@/shell/sdk';
import { boardQuery } from '../api';
import { pipelineHeader } from '../format';
import { useCrmLive } from '../hooks/useCrmLive';
import type { CrmSearch } from '../search-params';
import { useProjectCurrency } from '../use-project-currency';
import { boardTotals } from './board-model';
import { NewCompanyDialog } from './NewCompanyDialog';
import { NewPersonDialog } from './NewPersonDialog';

const EVERYONE = 'all';

/** The Owner select (mockup `ownerSelect('crmOwner', 'Owner')`): Everyone plus the owners in the CRM. */
function OwnerSelect({
  owner,
  onChange,
}: {
  owner: string | undefined;
  onChange: (userId: string | undefined) => void;
}) {
  // The directory the shell already loads, not the first 200 companies (PF-20): any person can own.
  const directory = useAllPeople();
  const options = useMemo(
    () =>
      (directory.data ?? [])
        .map((p) => ({ value: p.id, label: p.display_name }))
        .sort((a, b) => a.label.localeCompare(b.label)),
    [directory.data],
  );
  const items = [{ value: EVERYONE, label: 'Everyone' }, ...options];
  const current = owner ?? EVERYONE;
  return (
    <Select
      items={items}
      value={current}
      onValueChange={(value) => {
        onChange(value === null || value === EVERYONE ? undefined : value);
      }}
    >
      <SelectTrigger aria-label="Owner" className="w-40">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {items.map((item) => (
          <SelectItem key={item.value} value={item.value}>
            {item.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

/** The sub line's totals change slowly: one read serves every tab for 10 minutes. */
const BOARD_SUMMARY_STALE_MS = 600_000;

/**
 * The CRM page frame (mockup `vCrm` header). The title and the tabs (Pipeline, Companies,
 * Contacts, Signals) are the shell's view bar; this fills its end slot with the sub line, the Owner select
 * and the primary "New company" button, mounts the New company dialog for `?new=1`, and keeps the
 * auxiliary reads live.
 */
export function CrmLayout({
  search,
  children,
  contactsTab = false,
}: {
  search: CrmSearch;
  children: ReactNode;
  /** The Contacts tab also offers "New person" (mockup `vCrm` actions). */
  contactsTab?: boolean;
}) {
  useCrmLive();
  const [personOpen, setPersonOpen] = useState(false);
  const router = useRouter();
  const board = useQuery({
    ...boardQuery({ limit_per_stage: 1 }),
    staleTime: BOARD_SUMMARY_STALE_MS,
  });
  const currency = useProjectCurrency();
  const totals = board.data ? boardTotals(board.data.stages) : undefined;
  const setSearch = (patch: Partial<CrmSearch>): void => {
    void router.navigate({
      to: '.',
      search: (previous: Record<string, unknown>) => {
        const next: Record<string, unknown> = { ...previous, ...patch };
        for (const [k, v] of Object.entries(next))
          if (v === undefined) Reflect.deleteProperty(next, k);
        return next;
      },
      replace: true,
    } as never);
  };
  return (
    <>
      <ViewBarSlot placement="end">
        {totals && board.data ? (
          <p className="min-w-0 max-w-[40vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
            {pipelineHeader(totals, currency)}
          </p>
        ) : null}
        <OwnerSelect
          owner={search.owner}
          onChange={(owner) => {
            setSearch({ owner });
          }}
        />
        {contactsTab ? (
          <Button
            size="sm"
            onClick={() => {
              setPersonOpen(true);
            }}
          >
            <Icon icon={Plus} size={14} />
            New person
          </Button>
        ) : null}
        <Button
          variant="primary"
          size="sm"
          onClick={() => {
            setSearch({ new: 1 });
          }}
        >
          <Icon icon={Plus} size={14} />
          New company
        </Button>
      </ViewBarSlot>
      {children}
      {personOpen ? (
        <NewPersonDialog
          onClose={() => {
            setPersonOpen(false);
          }}
        />
      ) : null}
      <NewCompanyDialog
        open={search.new === 1}
        stage={search.stage}
        onOpenChange={(open) => {
          if (!open) setSearch({ new: undefined, stage: undefined });
        }}
      />
    </>
  );
}
