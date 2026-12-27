import { parseQueryKey } from '@wrapt/api-client/query';
import { Button, buttonVariants } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { Radio } from 'lucide-react';
import type { ReactNode } from 'react';
import { EntityChip, useEntity } from '@/shell/sdk';
import { addSuggestion, ignoreSuggestion, suggestionsQuery } from '../api';
import type { Company, Deal } from '../types';
import { NamedChip } from './NamedChip';
import { StageGlyph } from './StageGlyph';

/*
 * P5: the Inbox renderers of the three CRM item types. The shell draws the severity bar and the
 * title and mounts a renderer under it, handing it only the item id, so the renderer reads the
 * item from the shell's Inbox lists in the query cache (as the Loops and Threads renderers do).
 * `crm.deal_assigned` and `crm.no_next_action` are about a deal (`subject_ref` is `D-n`);
 * `crm.company_suggested` has no subject: its title names the domain (D9).
 */

interface InboxItemLike {
  id: string;
  title?: string;
  subject_ref?: string | null;
  source_ref?: string | null;
}

const itemsOf = (data: unknown): InboxItemLike[] => {
  if (typeof data !== 'object' || data === null) return [];
  const record = data as { items?: unknown; pages?: unknown };
  if (Array.isArray(record.items)) return record.items as InboxItemLike[];
  if (Array.isArray(record.pages)) return record.pages.flatMap(itemsOf);
  return [];
};

const isShellInboxList = (queryKey: readonly unknown[]): boolean => {
  const key = parseQueryKey(queryKey);
  return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
};

/** The item with this id from any Inbox list the shell holds (the Inbox grid or a Home panel). */
function useInboxItem(id: string): InboxItemLike | undefined {
  const queryClient = useQueryClient();
  for (const query of queryClient
    .getQueryCache()
    .findAll({ predicate: (q) => isShellInboxList(q.queryKey) })) {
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

/** A company or deal chip with the company's name and the stage glyph, never a bare id. */
function CrmChip({ refId }: { refId: string }) {
  const entity = useEntity(refId);
  const isDeal = refId.startsWith('D-');
  const data = entity.data as Company | Deal | undefined;
  const title = isDeal
    ? (data as Partial<Deal> | undefined)?.company?.name
    : (data as Company | undefined)?.name;
  // A row borrowed from a cached list has no deal: the glyph waits for the full entity.
  const full = entity.isPlaceholderData ? undefined : data;
  const deal = isDeal ? (full as Deal | undefined) : (full as Company | undefined)?.deal;
  return (
    <EntityChip
      refId={refId}
      title={title}
      icon={
        full ? (
          <StageGlyph stage={deal?.stage} kind={deal?.stage_kind} name={deal?.stage_name} />
        ) : undefined
      }
    />
  );
}

/** The row sits in a clickable grid cell: a control inside it must not select the item. */
const stop = (event: { stopPropagation: () => void }) => {
  event.stopPropagation();
};

function OpenDeal({ deal }: { deal: string }) {
  return (
    <Link
      to="/crm/deals/$key"
      params={{ key: deal }}
      className={buttonVariants({ size: 'sm' })}
      onClick={stop}
    >
      Open deal
    </Link>
  );
}

/** `crm.deal_assigned`: the deal by its company's name, with the stage, and *Open deal*. */
export function DealAssigned({ id }: { id: string }) {
  const deal = useInboxItem(id)?.subject_ref;
  if (!deal) return null;
  return (
    <Line>
      <span>Assigned to you:</span>
      <CrmChip refId={deal} />
      <OpenDeal deal={deal} />
    </Line>
  );
}

/** `crm.no_next_action`: the deal by name, what is missing, and *Open deal* to set one. */
export function NoNextAction({ id }: { id: string }) {
  const deal = useInboxItem(id)?.subject_ref;
  if (!deal) return null;
  return (
    <Line>
      <CrmChip refId={deal} />
      <span>Plan the next follow-up or meeting.</span>
      <OpenDeal deal={deal} />
    </Line>
  );
}

/** The domain a `crm.company_suggested` title names: "Add cobaltworks.example to the CRM?". */
export const domainOf = (title: string | undefined): string | undefined =>
  /^Add (\S+) to the CRM\?$/.exec(title ?? '')?.[1];

/** `crm.company_suggested`: the company met on a call, with *Add* and *Not relevant*. */
export function CompanySuggested({ id }: { id: string }) {
  const item = useInboxItem(id);
  const domain = domainOf(item?.title);
  const queryClient = useQueryClient();
  const suggestions = useQuery({ ...suggestionsQuery(), enabled: domain !== undefined });
  const suggestion = suggestions.data?.find((s) => s.domain === domain);
  const settle = () =>
    queryClient.invalidateQueries({ predicate: (q) => isShellInboxList(q.queryKey) });
  const add = useMutation({
    mutationFn: () =>
      addSuggestion(domain ?? '', suggestion ? { name: suggestion.derived_name } : {}),
    onSuccess: settle,
  });
  const ignore = useMutation({
    mutationFn: () => ignoreSuggestion(domain ?? ''),
    onSuccess: settle,
  });
  if (domain === undefined) return null;
  const done = add.isSuccess ? 'Added to the CRM' : ignore.isSuccess ? 'Marked not relevant' : null;
  const busy = add.isPending || ignore.isPending;
  const name = suggestion?.derived_name ?? domain;
  return (
    <Line>
      <span className="font-medium text-fg">{name}</span>
      {name !== domain && <span>{domain}</span>}
      {suggestion?.first_caller_ref && <NamedChip refId={suggestion.first_caller_ref} />}
      {done ? (
        <span role="status">{done}</span>
      ) : suggestions.isSuccess && !suggestion ? (
        <span role="status">Already handled</span>
      ) : (
        <>
          <Button
            size="sm"
            disabled={busy || !suggestion}
            onClick={(event) => {
              stop(event);
              add.mutate();
            }}
          >
            Add
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={busy || !suggestion}
            onClick={(event) => {
              stop(event);
              ignore.mutate();
            }}
          >
            Not relevant
          </Button>
        </>
      )}
      {(add.isError || ignore.isError) && (
        <span role="alert" className="text-bad-ink">
          Could not save. Try again.
        </span>
      )}
    </Line>
  );
}

/** `crm.signal`: one signal. The title carries the company's name and the text; *Open company*. */
export function Signal({ id }: { id: string }) {
  const company = useInboxItem(id)?.subject_ref;
  if (!company) return null;
  return (
    <Line>
      <Radio aria-hidden size={14} className="shrink-0 text-fg-3" />
      <CrmChip refId={company} />
      <Link
        to="/crm/companies/$key"
        params={{ key: company }}
        className={buttonVariants({ size: 'sm' })}
        onClick={stop}
      >
        Open company
      </Link>
    </Line>
  );
}

/** `crm.signal_folded`: the day's signals over the cap, in one item; *Open signals*. */
export function SignalFolded() {
  return (
    <Line>
      <Radio aria-hidden size={14} className="shrink-0 text-fg-3" />
      <Link to="/crm/signals" className={buttonVariants({ size: 'sm' })} onClick={stop}>
        Open signals
      </Link>
    </Line>
  );
}
