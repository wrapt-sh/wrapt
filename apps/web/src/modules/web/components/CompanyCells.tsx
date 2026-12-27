import { toApiError } from '@wrapt/api-client/query';
import { Button, Icon } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { notify, usePeek, usePluginEnabled } from '@/shell/sdk';
import { addToCrm } from '../api';
import { nameFromDomain } from '../format';
import type { CompanyVisitRow } from '../types';
import { CrmChip } from './CompanyChip';

/** The key the drawer opens a row by: the CRM key, else the domain. */
export const rowId = (row: CompanyVisitRow): string => row.company?.key ?? row.domain;
/** Companies by CRM name, else by domain (never an id). */
export const rowName = (row: CompanyVisitRow): string => row.company?.name ?? row.domain;

/**
 * "Add to CRM" for a row (D13): one handler for the table and the drawer. A created company
 * toasts "<name> added to Inbound" with Open, a `409` names the company that already holds the
 * domain; either way the row shows that company's chip at once (`known`) and again from the server
 * after its refetch.
 */
export function useAddToCrm() {
  const peek = usePeek();
  const [known, setKnown] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const add = async (domain: string): Promise<void> => {
    if (busy !== null) return;
    setBusy(domain);
    try {
      const result = await addToCrm(domain);
      if (result.kind === 'created') {
        notify({
          title: `${result.name} added to ${result.stage}`,
          action: {
            label: 'Open',
            onClick: () => {
              void peek.open(result.key);
            },
          },
        });
      } else {
        notify({ title: `${nameFromDomain(domain)} is already in the CRM` });
      }
      setKnown((k) => ({ ...k, [domain]: result.key }));
    } catch (error) {
      notify({ title: toApiError(error).message || 'Could not add the company to the CRM.' });
    } finally {
      setBusy(null);
    }
  };
  return { known, busy, add };
}

/** The CRM cell: the chip and the stage label, or the **Add to CRM** button. */
export function CrmCell({
  row,
  canAdd,
  add,
}: {
  row: CompanyVisitRow;
  canAdd: boolean;
  add: ReturnType<typeof useAddToCrm>;
}) {
  // Adding a company, and its chip, are the CRM's: nothing while that plugin is not enabled (PL7).
  const crm = usePluginEnabled('crm');
  const key = row.company?.key ?? add.known[row.domain];
  if (!crm) return null;
  if (key)
    return (
      <>
        <CrmChip refId={key} title={row.company?.name} />
        {row.company?.stage ? (
          <span className="ml-1.5 text-[12px] text-fg-3">{row.company.stage.label}</span>
        ) : null}
      </>
    );
  if (!canAdd) return null;
  return (
    <Button
      size="sm"
      disabled={add.busy !== null}
      onClick={() => {
        void add.add(row.domain);
      }}
    >
      <Icon icon={Plus} size={14} />
      Add to CRM
    </Button>
  );
}

/** What a failed drawer read says: 404 is also what a company the viewer cannot read answers. */
export function failureText(error: unknown, what: string): { text: string; retry: boolean } {
  const api = toApiError(error);
  if (api.kind === 'not_found')
    return { text: `This ${what} was not found or you cannot see it.`, retry: false };
  return { text: `The ${what} could not be loaded.`, retry: true };
}

export const NO_PII =
  'Names and emails need access to personal analytics data (data class analytics.pii). Ask an admin for access.';

export function FailedRead({
  error,
  what,
  onRetry,
}: {
  error: unknown;
  what: string;
  onRetry: () => void;
}) {
  const { text, retry } = failureText(error, what);
  return (
    <div role="alert" className="flex items-center gap-3 text-bad-ink">
      <span>{text}</span>
      {retry ? (
        <Button size="sm" onClick={onRetry}>
          Retry
        </Button>
      ) : null}
    </div>
  );
}
