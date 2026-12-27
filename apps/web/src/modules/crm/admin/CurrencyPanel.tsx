import { toApiError, unwrap } from '@wrapt/api-client/query';
import { Button, cn } from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { guardedMutationFn, moduleRequest, notify, Panel, useCurrentProject } from '@/shell/sdk';
import { projectCurrencyQuery, useProjectCurrency } from '../use-project-currency';
import { SELECT, SettingRow } from './SettingsPanel';

/** The currencies offered (`mockup` `CUR_SYM`); the current one is always in the list. */
export const CURRENCIES: readonly string[] = ['USD', 'EUR', 'GBP'];

const HOLDS_AMOUNTS = 'project.currency_has_amounts';
const GUARDS_MISSING = 'projects.currency_guards_missing';

interface Change {
  currency: string;
  acknowledge_relabel?: boolean;
}

async function changeCurrency(slug: string, body: Change): Promise<{ currency: string }> {
  return unwrap(
    await moduleRequest<{ currency: string }>('POST', '/api/v1/projects/{slug}:changeCurrency', {
      pathParams: { slug },
      body,
    }),
  );
}

/** A failed change in words; the two guard refusals have their own notes. */
function failureText(error: unknown): string {
  const e = toApiError(error);
  if (e.kind === 'offline') return 'You are offline. The currency was not changed.';
  if (e.kind === 'maintenance') return 'Wrapt is read-only for maintenance. Try again later.';
  if (e.status === 403) return 'Only an admin of this project can change its currency.';
  if (e.kind === 'validation' || e.kind === 'conflict')
    return e.problem?.detail ?? e.problem?.title ?? 'The currency was not changed. Try again.';
  return 'The currency was not changed. Try again.';
}

/** The mockup's `.conn-note`: a sentence with an icon, warm when it warns. */
function Note({ warn = false, children }: { warn?: boolean; children: ReactNode }) {
  return (
    <div
      className={cn(
        'flex items-start gap-2 rounded-[7px] px-3 py-[9px] text-[12.5px]',
        warn ? 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]' : 'bg-sunken',
      )}
    >
      <Info
        aria-hidden="true"
        className={cn('mt-px size-3.5 flex-none', warn ? 'text-warn-ink' : 'text-fg-3')}
      />
      <span>{children}</span>
    </div>
  );
}

/**
 * Admin → CRM → Currency (`mockup` `crmCurrencyPanel`): the project's one currency, which every
 * deal value, price and Campaigns amount of the project is in. It moved here from the project's
 * General tab, because it is the plugins' data (PRD-14 PRJ-FR-51). The value is still
 * the project's (`projects.project.currency`, ADR-0112), shared with Campaigns, and a change is
 * `POST /projects/{slug}:changeCurrency` with its guards (PRJ-FR-53): while a module holds amounts
 * the server refuses until the admin acknowledges the relabel, and while a module's guard is
 * missing it refuses outright. A change applies at once, apart from the pricing draft.
 */
export function CurrencyPanel() {
  const queryClient = useQueryClient();
  const project = useCurrentProject();
  const current = useProjectCurrency();
  const [wanted, setWanted] = useState<string | null>(null);
  const slug = project?.slug;

  const change = useMutation<{ currency: string }, Error, Change>({
    mutationFn: guardedMutationFn((body: Change) => {
      if (slug === undefined) return Promise.reject(new Error('No project is open.'));
      return changeCurrency(slug, body);
    }),
    retry: false,
    onSuccess: async (saved, body) => {
      setWanted(null);
      if (slug === undefined) return;
      const key = projectCurrencyQuery(slug).queryKey;
      queryClient.setQueryData(key, { currency: saved.currency });
      notify({
        title: `${project?.name ?? 'The project'} now uses ${body.currency}. No amount was converted.`,
      });
      await queryClient.invalidateQueries({ queryKey: key });
    },
  });

  const code = change.isError ? toApiError(change.error).code : undefined;
  const holdsAmounts = code === HOLDS_AMOUNTS && wanted !== null;
  const guardsMissing = code === GUARDS_MISSING;
  // While the guards are missing nothing is applied: the select goes back to the real currency.
  const shown = guardsMissing ? current : (wanted ?? current);
  const choices = CURRENCIES.includes(current) ? CURRENCIES : [current, ...CURRENCIES];
  const name = project?.name ?? 'This project';

  return (
    <Panel title="Currency" note={`${name} · shared with Campaigns`}>
      <div className="flex flex-col gap-2">
        <SettingRow
          label="Project currency"
          hint="Every deal value, price and Campaigns amount in this project is in it. A Stripe price listed in another currency is offered only when Stripe has a price in this one; nothing is converted."
        >
          <select
            aria-label="Currency"
            className={SELECT}
            value={shown}
            disabled={slug === undefined || change.isPending}
            onChange={(event) => {
              const next = event.target.value;
              change.reset();
              if (next === current) {
                setWanted(null);
                return;
              }
              setWanted(next);
              change.mutate({ currency: next });
            }}
          >
            {choices.map((c) => (
              <option key={c} value={c}>
                {c}
              </option>
            ))}
          </select>
        </SettingRow>
        {holdsAmounts ? (
          <Note warn>
            {name} holds amounts. Changing the currency to {wanted} would relabel them; no amount is
            converted.{' '}
            <Button
              size="sm"
              onClick={() => {
                change.mutate({ currency: wanted, acknowledge_relabel: true });
              }}
            >
              Change anyway
            </Button>{' '}
            <Button
              size="sm"
              onClick={() => {
                setWanted(null);
                change.reset();
              }}
            >
              Keep {current}
            </Button>
          </Note>
        ) : null}
        {guardsMissing ? (
          <Note warn>
            Changing the currency is unavailable until every module reports its amounts, so none can
            be relabelled by mistake. Nothing was changed.
          </Note>
        ) : null}
        {change.isError && !holdsAmounts && !guardsMissing ? (
          <p role="alert" className="text-sm text-bad-ink">
            {failureText(change.error)}
          </p>
        ) : null}
      </div>
    </Panel>
  );
}
