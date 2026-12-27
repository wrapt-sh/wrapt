import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { addSpend, patchSpend } from '../api';
import { currencyMismatchText, isCurrencyMismatch } from '../currency-model';
import { useCompanyCurrency } from '../hooks/useCompanyCurrency';
import { formatDay, toMinor } from '../model';
import { describeSpendChange } from '../page-model';
import type { Campaign, NewSpend, SpendEntry, SpendPatch } from '../types';
import { actionErrorText } from './action-error';
import { CurrencyHint, UnitInput } from './CurrencyParts';
import { Field } from './NewCampaignDialog';

const today = (): string => new Date().toISOString().slice(0, 10);
const major = (minor: number): string => String(minor / 100);

/** The changed fields of an edited entry; the form's empty text clears a text field. */
export function spendPatch(
  entry: SpendEntry,
  form: {
    date: string;
    amount: number;
    /** Whether the amount field was changed; only then is the money sent (see below). */
    amountEdited: boolean;
    /** The company currency, the one a corrected amount is sent in. */
    currency: string;
    channel: string;
    note: string;
    invoice: string;
  },
): SpendPatch {
  const patch: SpendPatch = {};
  if (form.date !== entry.date) patch.date = form.date;
  // A note or date edit never replaces the money. An entry in another currency is only changed by
  // an explicit correction: the edited amount, sent in the company currency.
  if (form.amountEdited) {
    const minor = toMinor(form.amount);
    if (minor !== entry.amount.amount_minor || form.currency !== entry.amount.currency)
      patch.amount = { amount_minor: minor, currency: form.currency };
  }
  if (form.channel.trim() !== entry.channel) patch.channel = form.channel.trim();
  if (form.note.trim() !== entry.note) patch.note = form.note.trim();
  if (form.invoice.trim() !== (entry.invoice_url ?? '')) patch.invoice_url = form.invoice.trim();
  return patch;
}

/**
 * Add or edit one spend entry (date, amount, channel, note, invoice link). The amount is in the
 * company currency, shown as a fixed unit: there is no currency choice, and submit stays off with
 * a retry hint until the currency is known. A `422 currency_mismatch` shows inline. An edit also
 * lists the entry's history: who changed what, and when. Mount it per use (it starts from `entry`).
 */
export function SpendDialog({
  campaign,
  entry,
  open,
  onOpenChange,
}: {
  campaign: Campaign;
  entry?: SpendEntry | undefined;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const id = useId();
  const [date, setDate] = useState(entry?.date ?? today());
  const initialAmount = entry ? major(entry.amount.amount_minor) : '';
  const [amount, setAmount] = useState(initialAmount);
  const [channel, setChannel] = useState(entry?.channel ?? '');
  const [note, setNote] = useState(entry?.note ?? '');
  const [invoice, setInvoice] = useState(entry?.invoice_url ?? '');
  const [problem, setProblem] = useState<string>();
  const [mismatch, setMismatch] = useState(false);
  const { currency, isReady, retry } = useCompanyCurrency();
  // An entry keeps its own currency on screen until its amount is changed; the correction is in
  // the company currency.
  const unit = entry && amount === initialAmount ? entry.amount.currency : currency;

  const save = useMutation({
    mutationFn: (input: { value: number; currency: string; edited: boolean }) => {
      if (entry) {
        const patch = spendPatch(entry, {
          date,
          amount: input.value,
          amountEdited: input.edited,
          currency: input.currency,
          channel,
          note,
          invoice,
        });
        return Object.keys(patch).length === 0
          ? Promise.resolve(entry)
          : patchSpend(campaign.key, entry.id, patch, entry.version);
      }
      const body: NewSpend = {
        date,
        amount: { amount_minor: toMinor(input.value), currency: input.currency },
        ...(channel.trim() === '' ? {} : { channel: channel.trim() }),
        ...(note.trim() === '' ? {} : { note: note.trim() }),
        ...(invoice.trim() === '' ? {} : { invoice_url: invoice.trim() }),
      };
      return addSpend(campaign.key, body);
    },
    onSuccess: () => {
      onOpenChange(false);
    },
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      const refused = isCurrencyMismatch(error);
      setMismatch(refused);
      setProblem(refused ? currencyMismatchText(currency) : actionErrorText(error));
    },
  });

  const submit = (): void => {
    setProblem(undefined);
    setMismatch(false);
    if (currency === undefined) return;
    const value = Number(amount);
    if (amount.trim() === '' || !Number.isFinite(value) || value <= 0) {
      setProblem('Enter an amount above zero.');
      return;
    }
    if (date === '') {
      setProblem('Choose the date of the spend.');
      return;
    }
    save.mutate({ value, currency, edited: amount !== initialAmount });
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[520px]">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">{entry ? 'Edit spend' : 'Add spend'}</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {campaign.key} · {campaign.name}
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <div className="grid grid-cols-2 gap-3">
              <Field label="Date" id={`${id}-date`}>
                <Input
                  id={`${id}-date`}
                  type="date"
                  value={date}
                  onChange={(event) => {
                    setDate(event.target.value);
                  }}
                />
              </Field>
              <Field label="Amount" id={`${id}-amount`}>
                <UnitInput
                  id={`${id}-amount`}
                  unit={unit}
                  invalid={mismatch}
                  type="number"
                  min={0}
                  step="0.01"
                  value={amount}
                  placeholder="420"
                  onChange={(event) => {
                    setAmount(event.target.value);
                  }}
                />
              </Field>
            </div>
            {isReady ? null : <CurrencyHint retry={retry} />}
            <Field label="Channel" id={`${id}-channel`}>
              <Input
                id={`${id}-channel`}
                list={`${id}-channels`}
                value={channel}
                placeholder="LinkedIn"
                onChange={(event) => {
                  setChannel(event.target.value);
                }}
              />
              <datalist id={`${id}-channels`}>
                {campaign.channels.map((c) => (
                  <option key={c} value={c} />
                ))}
              </datalist>
            </Field>
            <Field label="Note" id={`${id}-note`}>
              <Input
                id={`${id}-note`}
                value={note}
                onChange={(event) => {
                  setNote(event.target.value);
                }}
              />
            </Field>
            <Field label="Invoice link" id={`${id}-invoice`}>
              <Input
                id={`${id}-invoice`}
                type="url"
                value={invoice}
                placeholder="https://billing.acme.example/invoices/1042"
                onChange={(event) => {
                  setInvoice(event.target.value);
                }}
              />
            </Field>
            {entry && entry.history.length > 0 ? (
              <section aria-label="Spend history" className="flex flex-col gap-1.5">
                <h4 className="text-sm font-medium text-fg-2">History</h4>
                <ul className="flex flex-col gap-1 text-[12.5px] text-fg-2">
                  {entry.history.map((h) => (
                    <li key={`${h.at}-${Object.keys(h.to).join(',')}`}>
                      <span className="text-fg-3">
                        {formatDay(h.at)}, {h.by.name}:
                      </span>{' '}
                      {describeSpendChange(h).join('; ')}
                    </li>
                  ))}
                </ul>
              </section>
            ) : null}
            {problem ? (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {problem}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button
              type="button"
              onClick={() => {
                onOpenChange(false);
              }}
            >
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={save.isPending || !isReady}>
              {entry ? 'Save' : 'Add spend'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
