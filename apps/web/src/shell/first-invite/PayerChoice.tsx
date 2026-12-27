import type { AiPayerChoice, AiPayerView, PooledAcceptance } from '@wrapt/api-client/platform';
import { cn, Pill } from '@wrapt/ui';
import { useId } from 'react';
import { usePerson } from '@/shell/people/use-people';
import { formatWhen, PAYER_ACCEPT, PAYER_DETAIL, PAYER_LABEL, PERSONAL_SEATS_NOTE } from './copy';

/**
 * The mockup's "Already recorded: …" line under the acceptance. It names the person who recorded
 * the acceptance (`accepted_by`, through the people lookup), never who chose; when the name cannot
 * be resolved it leaves the name out.
 */
function RecordedLine({ acceptance }: { acceptance: PooledAcceptance | null }) {
  const person = usePerson(acceptance?.accepted_by);
  if (acceptance === null)
    return (
      <span className="text-[12px] text-fg-3">
        Your acceptance is recorded with your name and the date.
      </span>
    );
  const name = person.person?.display_name;
  return (
    <span className="text-[12px] text-fg-3">
      Already recorded: {name ? `${name}, ` : ''}
      {formatWhen(acceptance.accepted_at)}. Switching back reuses it.
    </span>
  );
}

/**
 * The choice of who pays for AI accounts (mockup `fiPayerChoice`), shared by the first-invite
 * checklist row and the Who pays dialog of the pool section: a radiogroup of `.fi-opt` labels with
 * native radios (company account, pooled seats, then bring-your-own disabled with `Coming later`),
 * an option the server says cannot be selected disabled with its reason, the acceptance of pooled
 * seats right under the Pooled seats option while it is picked, and the personal-seats sentence.
 * `recorded` is the acceptance the server already holds, wherever it came from.
 */
export function PayerChoice({
  view,
  value,
  onValueChange,
  accepted,
  onAcceptedChange,
  recorded,
}: {
  view: AiPayerView;
  value: AiPayerChoice | null;
  onValueChange: (choice: AiPayerChoice) => void;
  accepted: boolean;
  onAcceptedChange: (accepted: boolean) => void;
  recorded: PooledAcceptance | null;
}) {
  const ids = useId();
  const accept = (
    <div
      key="accept"
      id={`${ids}-accept`}
      className="flex flex-col gap-1 rounded-[7px] bg-sunken px-2.5 py-2"
    >
      <label className="flex items-center gap-2 py-[3px] text-[13px]">
        <input
          type="checkbox"
          checked={accepted}
          onChange={(event) => {
            onAcceptedChange(event.target.checked);
          }}
          className="m-0 size-[15px] accent-accent"
        />
        {PAYER_ACCEPT}
      </label>
      <RecordedLine acceptance={recorded} />
    </div>
  );
  const rows = (['company_account', 'pooled_seats', 'bring_your_own'] as const).flatMap(
    (choice) => {
      const option = view.options.find((o) => o.choice === choice);
      const later = choice === 'bring_your_own';
      const off = later || option?.selectable === false;
      const on = value === choice;
      const reason = !later && off ? option?.reason : null;
      const reasonId = `${ids}-${choice}-reason`;
      const row = (
        <label
          key={choice}
          className={cn(
            'flex items-start gap-2 rounded-lg border border-line px-2.5 py-2 text-md',
            on && 'border-accent bg-sunken',
            off ? 'cursor-not-allowed opacity-60' : 'cursor-pointer',
          )}
        >
          <input
            type="radio"
            name={`${ids}-payer`}
            value={choice}
            checked={on}
            disabled={off}
            aria-describedby={reason ? reasonId : undefined}
            onChange={() => {
              onValueChange(choice);
            }}
            className="mt-[3px] accent-accent"
          />
          <span className="flex flex-col gap-0.5">
            <span>
              <span className="font-medium">{PAYER_LABEL[choice]}</span>
              {later ? (
                <>
                  {' '}
                  <Pill variant="idle">Coming later</Pill>
                </>
              ) : null}
            </span>
            <span className="text-[12px] text-fg-3">{PAYER_DETAIL[choice]}</span>
            {reason ? (
              <span id={reasonId} className="text-[12px] text-fg-3">
                {reason}
              </span>
            ) : null}
          </span>
        </label>
      );
      return choice === 'pooled_seats' && on ? [row, accept] : [row];
    },
  );
  return (
    <div
      role="radiogroup"
      aria-label="Who pays for AI accounts"
      className="ml-[30px] flex flex-col gap-2"
    >
      {rows}
      <span id={`${ids}-personal`} className="text-[12px] text-fg-3">
        {PERSONAL_SEATS_NOTE}
      </span>
    </div>
  );
}
