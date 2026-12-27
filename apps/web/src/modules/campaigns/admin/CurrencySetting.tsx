import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { notify, Panel, useStepUp } from '@/shell/sdk';
import { changeCompanyCurrency, currencyPreviewQuery, currencyQuery, moduleCodeOf } from '../api';
import { SELECT_CLASS } from '../components/ListControls';
import { CurrencyMismatchList } from '../components/CurrencyMismatchList';
import { ERROR_MESSAGE } from '../model';

/** The currencies the setting offers; the current one is always in the list. */
export const CURRENCY_CHOICES = ['USD', 'EUR', 'GBP', 'CAD', 'AUD', 'CHF', 'SEK', 'PLN'] as const;

/** What the change does, said before it is saved. */
export const CURRENCY_WARNING =
  'Changing the currency does not convert existing amounts. The change is refused while any budget or spend row is in another currency than the new one, so correct those rows first.';

const ROWS_DIFFER = 'campaigns.currency_rows_differ';

function failureText(error: unknown): string {
  const e = toApiError(error);
  if (e.status === 403) return 'Only an admin can change the company currency.';
  if (moduleCodeOf(e) === ROWS_DIFFER) return ERROR_MESSAGE[ROWS_DIFFER] ?? '';
  return 'The currency was not changed. Try again.';
}

/** The count of the rows a target would leave in another currency; `+` when the list is cut. */
function previewText(rows: number, truncated: boolean, target: string): string {
  const count = `${String(rows)}${truncated ? '+' : ''}`;
  const one = rows === 1 && !truncated;
  const are = one ? 'row is' : 'rows are';
  return `${count} ${are} not in ${target}, so the change is refused until ${
    one ? 'it is' : 'they are'
  } corrected.`;
}

/**
 * Admin > Campaigns > Currency (CMP-FR-48, ADR-0107 amendment): the company currency every
 * campaign amount is in, and the rows that are not. The change is `POST
 * /campaigns/currency:change` (admin). A different choice first reads the preview of that target
 * (`GET /campaigns/currency?currency=`) and warns with the count and the list of the rows that
 * would block it; only the confirm button saves, and the server still refuses with `409
 * campaigns.currency_rows_differ` when rows differ (shown inline, with the refreshed list). The
 * change needs a recent sign-in (step-up).
 */
export function CurrencySetting() {
  const currency = useQuery(currencyQuery());
  const stepUp = useStepUp();
  const [choice, setChoice] = useState<string>();
  const [problem, setProblem] = useState<string>();

  const current = currency.data?.currency;
  const selected = choice ?? current ?? '';
  const changed = current !== undefined && selected !== current;
  const preview = useQuery({ ...currencyPreviewQuery(selected), enabled: changed });
  const differing = preview.data?.other_currency_rows ?? null;
  const differCount = differing === null ? 0 : differing.campaigns.length + differing.spend.length;
  const options = [...new Set([...(current === undefined ? [] : [current]), ...CURRENCY_CHOICES])];

  const save = useMutation({
    mutationFn: (next: string) => changeCompanyCurrency(next, newIdempotencyKey()),
    onSuccess: (_record, next) => {
      setChoice(undefined);
      setProblem(undefined);
      stepUp.dismiss();
      notify({ title: `Company currency is now ${next}` });
    },
    onError: (error) => {
      if (stepUp.handle(error)) return;
      setProblem(failureText(error));
    },
  });

  if (currency.isPending)
    return (
      <p role="status" className="text-sm text-fg-3">
        Loading the company currency…
      </p>
    );
  if (currency.isError)
    return (
      <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
        Could not load the company currency.
        <Button
          size="sm"
          onClick={() => {
            void currency.refetch();
          }}
        >
          Try again
        </Button>
      </div>
    );

  return (
    <div className="flex flex-col gap-4">
      <Panel title="Company currency">
        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="max-w-[60ch]">
              <div className="text-sm font-medium">
                Currency for budgets, spend and cost per result
              </div>
              <p className="text-[12.5px] text-fg-3">
                Every campaign amount is in this one currency. Rows in another currency are excluded
                from totals and refused when someone enters them. Nothing is converted.
              </p>
            </div>
            <select
              aria-label="Company currency"
              className={`${SELECT_CLASS} w-auto`}
              value={selected}
              onChange={(event) => {
                setProblem(undefined);
                setChoice(event.target.value);
              }}
            >
              {options.map((code) => (
                <option key={code} value={code}>
                  {code}
                </option>
              ))}
            </select>
          </div>
          {changed ? (
            <div
              role="note"
              className="flex flex-col items-start gap-2 rounded-[7px] border border-warn px-2.5 py-2 text-[12.5px]"
            >
              <span>
                <b className="font-medium">
                  Change the company currency from {current} to {selected}?
                </b>{' '}
                {CURRENCY_WARNING}
              </span>
              <span>
                {preview.isPending
                  ? 'Checking which rows would block the change…'
                  : preview.isError
                    ? 'The rows that would block the change could not be checked. The server refuses the change if there are any.'
                    : differing === null
                      ? null
                      : differCount === 0
                        ? `No row is in another currency than ${selected}, so the change can go ahead.`
                        : previewText(differCount, differing.truncated, selected)}
              </span>
              <span className="flex gap-2">
                <Button
                  size="sm"
                  variant="primary"
                  disabled={save.isPending}
                  onClick={() => {
                    setProblem(undefined);
                    save.mutate(selected);
                  }}
                >
                  Change to {selected}
                </Button>
                <Button
                  size="sm"
                  onClick={() => {
                    setChoice(undefined);
                    setProblem(undefined);
                  }}
                >
                  Cancel
                </Button>
              </span>
            </div>
          ) : null}
          {stepUp.prompt}
          {problem ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {problem}
            </p>
          ) : null}
        </div>
      </Panel>
      {changed && differCount > 0 ? (
        <CurrencyMismatchList
          rows={differing}
          title="Rows that block the change"
          note={`not in ${selected}`}
        />
      ) : null}
      <CurrencyMismatchList rows={currency.data.other_currency_rows ?? null} />
    </div>
  );
}
