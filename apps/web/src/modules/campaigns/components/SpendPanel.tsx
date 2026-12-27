import { toApiError } from '@wrapt/api-client/query';
import { Button, cn, Icon, Meter, Switch } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Lock, Plus } from 'lucide-react';
import { useId, useState } from 'react';
import { notify, Panel } from '@/shell/sdk';
import { deleteSpend, spendQuery } from '../api';
import { burnRowsOf, moneyOrDash, spendTotalOf } from '../currency-model';
import { isImportedEntry } from '../import-model';
import { budgetMeterClass, formatDay, formatMoney } from '../model';
import { percent } from '../page-model';
import type { Campaign, SpendEntry } from '../types';
import { actionErrorText } from './action-error';
import { TablePanel, TD, TH } from './ListParts';
import { SpendDialog } from './SpendDialog';
import { SpendSources } from './SpendSources';
import { useAdSources } from './useAdSources';

/**
 * The spend panel (plan task 10): the single total, burn against the plan, the entries with
 * add, edit and delete. No entries is "No spend entered", never a zero. A reader sees the same
 * numbers without the buttons (plan R5).
 */
export function SpendPanel({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const spend = useQuery(spendQuery(campaign.key));
  const [dialog, setDialog] = useState<{ entry?: SpendEntry } | undefined>();
  const [confirming, setConfirming] = useState<string>();
  const [problem, setProblem] = useState<string>();
  const remove = useMutation({
    mutationFn: (id: string) => deleteSpend(campaign.key, id),
    onSuccess: () => {
      setConfirming(undefined);
    },
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      setProblem(actionErrorText(error));
      setConfirming(undefined);
    },
  });
  const sources = useAdSources(campaign.key);
  const switchId = useId();
  const data = spend.data;
  const entries = data?.items ?? [];
  // A currency with nothing spent is not a burn row: the panel never prints a zero amount.
  const burn = (data ? burnRowsOf(data) : []).filter((row) => row.spent_minor > 0);
  const total = data ? spendTotalOf(data) : undefined;
  return (
    <Panel
      title="Spend"
      actions={
        editable ? (
          <Button
            size="sm"
            onClick={() => {
              setDialog({});
            }}
          >
            <Icon icon={Plus} size={14} />
            Add spend
          </Button>
        ) : null
      }
    >
      {spend.isPending ? (
        <p role="status" className="text-sm text-fg-3">
          Loading spend…
        </p>
      ) : spend.isError || !data ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
          Could not load the spend.
          <Button
            size="sm"
            onClick={() => {
              void spend.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : (
        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
            <span className="text-[12.5px] text-fg-3">Spent</span>
            <span className="text-[18px] font-semibold">
              {total === undefined ? 'No spend entered' : moneyOrDash(total)}
            </span>
          </div>
          {data.other_currency_rows > 0 ? (
            <p role="note" className="text-[12.5px] text-fg-3">
              {data.other_currency_rows} {data.other_currency_rows === 1 ? 'row is' : 'rows are'} in
              another currency and left out of the total.
            </p>
          ) : null}
          {burn.length > 0 ? (
            <ul aria-label="Burn against the plan" className="flex flex-col gap-1.5">
              {burn.map((row) => {
                const ratio =
                  row.planned_minor !== null && row.planned_minor > 0
                    ? row.spent_minor / row.planned_minor
                    : undefined;
                const spent = formatMoney({
                  amount_minor: row.spent_minor,
                  currency: row.currency,
                });
                return (
                  <li
                    key={row.currency}
                    className="flex flex-wrap items-center gap-2.5 text-[12.5px]"
                  >
                    <Meter
                      label={`${row.currency} budget used`}
                      value={ratio === undefined ? null : ratio * 100}
                      className={cn('w-[200px]', budgetMeterClass(ratio))}
                    />
                    <span>
                      <b className="font-medium">{spent}</b>
                      {row.planned_minor !== null ? (
                        <span className="text-fg-3">
                          {' '}
                          of{' '}
                          {formatMoney({ amount_minor: row.planned_minor, currency: row.currency })}
                          {ratio === undefined ? '' : ` (${percent(ratio)})`}
                        </span>
                      ) : (
                        <span className="text-fg-3"> · no {row.currency} budget planned</span>
                      )}
                    </span>
                  </li>
                );
              })}
            </ul>
          ) : null}
          <div className="flex w-fit items-center gap-2 text-[12.5px] text-fg-2">
            <Switch
              id={`${switchId}-sources`}
              checked={sources.on}
              onCheckedChange={sources.setOn}
              aria-label="Show ad sources"
            />
            <label htmlFor={`${switchId}-sources`}>Show ad sources</label>
          </div>
          {sources.on ? (
            <SpendSources
              campaign={campaign.key}
              spend={data}
              summary={sources.summary}
              name={sources.name}
              editable={editable}
              removing={remove.isPending}
              onRemove={(id) => {
                setProblem(undefined);
                remove.mutate(id);
              }}
            />
          ) : null}
          {problem ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {problem}
            </p>
          ) : null}
          {entries.length === 0 ? (
            <p className="py-3 text-center text-sm text-fg-3">No spend entered.</p>
          ) : (
            <TablePanel>
              <table className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    <th className={TH}>Date</th>
                    <th className={`${TH} text-right`}>Amount</th>
                    <th className={TH}>Channel</th>
                    <th className={TH}>Note</th>
                    <th className={TH}>Entered by</th>
                    <th className={TH}>
                      <span className="sr-only">Actions</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {entries.map((e) => (
                    <tr key={e.id} className="group/row">
                      <td className={TD}>{formatDay(e.date)}</td>
                      <td className={`${TD} text-right font-mono`}>{formatMoney(e.amount)}</td>
                      <td className={TD}>{e.channel === '' ? '–' : e.channel}</td>
                      <td className={`${TD} text-fg-2`}>
                        {e.note === '' ? '–' : e.note}
                        {e.invoice_url ? (
                          <>
                            {' '}
                            <a
                              href={e.invoice_url}
                              target="_blank"
                              rel="noreferrer noopener"
                              className="text-accent-ink hover:underline"
                            >
                              Invoice
                            </a>
                          </>
                        ) : null}
                      </td>
                      <td className={`${TD} text-fg-2`}>{e.created_by.name}</td>
                      <td className={`${TD} text-right whitespace-nowrap`}>
                        {isImportedEntry(e) ? (
                          <span
                            role="img"
                            aria-label="Imported rows are read-only"
                            title="Imported rows are read-only"
                            className="inline-flex text-fg-3"
                          >
                            <Icon icon={Lock} size={13} />
                          </span>
                        ) : editable ? (
                          confirming === e.id ? (
                            <span className="inline-flex items-center gap-1.5">
                              <span className="text-fg-2">Delete this entry?</span>
                              <Button
                                size="sm"
                                disabled={remove.isPending}
                                aria-label={`Confirm delete of ${formatMoney(e.amount)} on ${formatDay(e.date)}`}
                                onClick={() => {
                                  setProblem(undefined);
                                  remove.mutate(e.id);
                                }}
                              >
                                Delete
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                onClick={() => {
                                  setConfirming(undefined);
                                }}
                              >
                                Keep
                              </Button>
                            </span>
                          ) : (
                            <span className="inline-flex gap-1">
                              <Button
                                size="sm"
                                variant="ghost"
                                aria-label={`Edit spend of ${formatMoney(e.amount)} on ${formatDay(e.date)}`}
                                onClick={() => {
                                  setDialog({ entry: e });
                                }}
                              >
                                Edit
                              </Button>
                              <Button
                                size="sm"
                                variant="ghost"
                                aria-label={`Delete spend of ${formatMoney(e.amount)} on ${formatDay(e.date)}`}
                                onClick={() => {
                                  setConfirming(e.id);
                                }}
                              >
                                Delete
                              </Button>
                            </span>
                          )
                        ) : null}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TablePanel>
          )}
        </div>
      )}
      {dialog ? (
        <SpendDialog
          key={dialog.entry?.id ?? 'new'}
          campaign={campaign}
          entry={dialog.entry}
          open
          onOpenChange={(open) => {
            if (!open) setDialog(undefined);
          }}
        />
      ) : null}
    </Panel>
  );
}
