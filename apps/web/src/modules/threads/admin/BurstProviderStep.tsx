import {
  Button,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
} from '@wrapt/ui';
import { Info } from 'lucide-react';
import { useId, useRef, useState, type KeyboardEvent } from 'react';
import { CHOICES, SERVER_CHOICE, useServerChoices } from './AddMachineChoices';
import { BackButton } from './DialogParts';
import { Note } from './RunnerParts';

/** The two places a temporary runner can run. */
export type BurstProvider = 'digitalocean' | 'aws';

interface Provider {
  value: BurstProvider;
  title: string;
  description: string;
}

/** The two cards, with the words of Add a machine's own. */
const PROVIDERS: readonly Provider[] = CHOICES.flatMap((c) =>
  c.value === 'digitalocean' || c.value === 'aws'
    ? [{ value: c.value, title: c.title, description: c.description }]
    : [],
);

/** The sentence every screen of a temporary runner carries. */
export const BURST_COST_NOTE =
  'A temporary runner keeps costing money until you remove it. Wrapt never removes it for you.';

/**
 * Start a temporary runner, second step (OV5c; mockup `buChoiceModal`): DigitalOcean or AWS, as
 * two radio cards, with the server's reason on a card that cannot be used. Continue goes to the
 * same form as Add a machine, in its temporary mode.
 */
export function BurstProviderStep({
  onBack,
  onClose,
  onContinue,
}: {
  onBack: () => void;
  onClose: () => void;
  onContinue: (provider: BurstProvider) => void;
}) {
  const ids = useId();
  const group = useRef<HTMLDivElement>(null);
  const available = useServerChoices();
  const [pick, setPick] = useState<BurstProvider>('digitalocean');
  const states = PROVIDERS.map((provider) => ({
    provider,
    state: available(SERVER_CHOICE[provider.value]),
  }));
  const chosen = states.find((s) => s.provider.value === pick)?.state;
  const enabled = states.filter((s) => s.state.usable);
  const tabStop = chosen?.usable === true ? pick : enabled[0]?.provider.value;

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const forward = event.key === 'ArrowRight' || event.key === 'ArrowDown';
    const backward = event.key === 'ArrowLeft' || event.key === 'ArrowUp';
    if (!forward && !backward) return;
    event.preventDefault();
    const at = enabled.findIndex((s) => s.provider.value === tabStop);
    const next = enabled[(at + (forward ? 1 : enabled.length - 1)) % enabled.length];
    if (next === undefined) return;
    setPick(next.provider.value);
    group.current
      ?.querySelector<HTMLButtonElement>(`[data-value="${next.provider.value}"]`)
      ?.focus();
  };

  return (
    <div className="flex flex-col">
      <DialogHeader>
        <DialogTitle>Start a temporary runner</DialogTitle>
        <DialogDescription>Extra capacity for a while. Where should it run?</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <div
          ref={group}
          role="radiogroup"
          aria-label="Where it runs"
          className="flex flex-col gap-2"
        >
          {states.map(({ provider, state }, i) => {
            const value = provider.value;
            const on = value === pick && state.usable;
            const key = `${ids}-${String(i)}`;
            return (
              <button
                key={value}
                type="button"
                role="radio"
                aria-checked={on}
                aria-labelledby={`${key}-t`}
                aria-describedby={`${key}-d`}
                data-value={value}
                tabIndex={value === tabStop ? 0 : -1}
                disabled={!state.usable}
                onClick={() => {
                  setPick(value);
                }}
                onKeyDown={onKeyDown}
                className={`grid w-full grid-cols-[18px_minmax(0,1fr)_auto] items-start gap-x-3 gap-y-1 rounded-[10px] border bg-surface px-3.5 py-3 text-left enabled:hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-60 max-[520px]:grid-cols-[18px_minmax(0,1fr)] ${
                  on ? 'border-fg shadow-[inset_0_0_0_1px_var(--fg)]' : 'border-line'
                }`}
              >
                <span
                  aria-hidden="true"
                  className={`mt-0.5 size-4 rounded-full ${on ? 'border-[5px] border-fg' : 'border-[1.5px] border-line-2'}`}
                />
                <span id={`${key}-t`} className="flex flex-wrap items-center gap-2 font-semibold">
                  {provider.title}
                </span>
                <span className="flex flex-wrap justify-end gap-1.5 max-[520px]:col-start-2 max-[520px]:justify-start">
                  {state.reason === undefined ? null : <Pill variant="idle">Not available</Pill>}
                </span>
                <span
                  id={`${key}-d`}
                  className="col-span-2 col-start-2 text-[13px] text-fg-2 max-[520px]:col-span-1"
                >
                  {provider.description}
                  {state.reason === undefined ? null : (
                    <>
                      <br />
                      <span className="text-[12.5px] text-warn-ink">{state.reason}</span>
                    </>
                  )}
                </span>
              </button>
            );
          })}
        </div>
        <Note icon={Info} warn>
          {BURST_COST_NOTE}
        </Note>
      </div>
      <DialogFooter>
        <BackButton onClick={onBack} />
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button
          type="button"
          variant="primary"
          disabled={chosen?.usable !== true}
          onClick={() => {
            onContinue(pick);
          }}
        >
          Continue
        </Button>
      </DialogFooter>
    </div>
  );
}
