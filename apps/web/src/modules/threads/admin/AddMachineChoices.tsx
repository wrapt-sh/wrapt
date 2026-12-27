import type { AddMachineChoice } from '@wrapt/api-client/platform';
import {
  Button,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useRef, type KeyboardEvent } from 'react';
import { useOnLaptop, type CloudChoice } from './CloudParts';
import { runnerServerOptionsQuery } from './queries';
import { NEEDS_ADDRESS } from './runner-copy';

/**
 * What a card of the first step stands for: the five choices of the server, a temporary cloud
 * runner (OV5c: DigitalOcean or AWS, asked on the next step) and Advanced.
 */
export type Where = 'machine' | CloudChoice | 'burst' | 'advanced';

export interface Choice {
  value: Where;
  title: string;
  description: string;
}

/** The mockup's `CR_CHOICES`, in its order and words. */
export const CHOICES: readonly Choice[] = [
  {
    value: 'machine',
    title: 'A machine you control',
    description:
      'A computer or server you already have. It shows a code, or you set it up with a command.',
  },
  {
    value: 'digitalocean',
    title: 'DigitalOcean',
    description:
      'Wrapt creates a server in your DigitalOcean account and installs the runner on it.',
  },
  {
    value: 'aws',
    title: 'AWS',
    description: 'Wrapt opens AWS with everything filled in; you create the server there.',
  },
  {
    value: 'other_provider',
    title: 'Another cloud provider',
    description:
      'Paste a setup block into the new server’s user data. Works with any provider that supports cloud-init.',
  },
  {
    value: 'kubernetes',
    title: 'A Kubernetes cluster',
    description: 'Install the runner into a namespace of your cluster with one Helm command.',
  },
  {
    value: 'burst',
    title: 'A temporary cloud runner',
    description: 'Extra capacity for when load rises. It keeps costing money until you remove it.',
  },
  {
    value: 'advanced',
    title: 'Advanced: connect a Docker host or a Kubernetes cluster with your own settings',
    description:
      'For operators: Wrapt reaches the host or cluster with settings and a secret you enter. Nothing is installed on it.',
  },
];

const UNREADABLE = 'Could not check what is available here. Close this and try again.';

/** What the server's `choice` name for a card is; Advanced and a temporary runner have none of their own. */
export const SERVER_CHOICE: Record<Exclude<Where, 'advanced' | 'burst'>, AddMachineChoice> = {
  machine: 'machine',
  digitalocean: 'digitalocean',
  aws: 'aws',
  other_provider: 'other_provider',
  kubernetes: 'kubernetes',
};

export interface Availability {
  usable: boolean;
  /** The server's plain sentence for an unavailable choice, shown on the card. */
  reason?: string | undefined;
  /** Still being read: disabled, with nothing said yet. */
  pending?: boolean;
}

/**
 * Whether each choice of the server can be used now (`runnerServerOptionsQuery`): usable, still
 * being read, or unusable with the server's plain reason.
 */
export function useServerChoices(): (choice: AddMachineChoice) => Availability {
  const options = useQuery(runnerServerOptionsQuery());
  return (choice) => {
    if (options.isError) return { usable: false, reason: UNREADABLE };
    if (options.data === undefined) return { usable: false, pending: true };
    const found = options.data.choices.find((c) => c.choice === choice);
    if (found === undefined) return { usable: false, reason: UNREADABLE };
    return found.available
      ? { usable: true }
      : { usable: false, reason: found.reason ?? 'Not available here.' };
  };
}

/**
 * Add a machine, first step (mockup `crChoiceModal`): where threads run, as seven radio cards.
 * Whether the cloud cards can be used comes from the server (`runnerServerOptionsQuery`); "A
 * machine you control" and "Advanced" never wait for it.
 */
export function AddMachineChoices({
  pick,
  onPick,
  onContinue,
  onClose,
}: {
  pick: Where;
  onPick: (pick: Where) => void;
  onContinue: () => void;
  onClose: () => void;
}) {
  const ids = useId();
  const group = useRef<HTMLDivElement>(null);
  const serverChoice = useServerChoices();
  const onLaptop = useOnLaptop();
  const availability = (value: Where): Availability => {
    if (value === 'advanced' || value === 'machine') return { usable: true };
    // A temporary runner is a DigitalOcean or an AWS server: usable when either is. Not on a
    // Wrapt with no stable address yet (mockup `buAvail`): one made from a computer is not designed.
    if (value === 'burst') {
      if (onLaptop) return { usable: false, reason: NEEDS_ADDRESS };
      const digitalocean = serverChoice('digitalocean');
      return digitalocean.usable || serverChoice('aws').usable ? { usable: true } : digitalocean;
    }
    return serverChoice(SERVER_CHOICE[value]);
  };
  const chosen = availability(pick);
  const enabled = CHOICES.filter((c) => availability(c.value).usable);
  const tabStop = chosen.usable ? pick : enabled[0]?.value;

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const forward = event.key === 'ArrowRight' || event.key === 'ArrowDown';
    const backward = event.key === 'ArrowLeft' || event.key === 'ArrowUp';
    if (!forward && !backward) return;
    event.preventDefault();
    const at = enabled.findIndex((c) => c.value === tabStop);
    const next = enabled[(at + (forward ? 1 : enabled.length - 1)) % enabled.length];
    if (next === undefined) return;
    onPick(next.value);
    group.current?.querySelector<HTMLButtonElement>(`[data-value="${next.value}"]`)?.focus();
  };

  return (
    <div className="flex flex-col">
      <DialogHeader>
        <DialogTitle>Add a machine</DialogTitle>
        <DialogDescription>Where should threads run?</DialogDescription>
      </DialogHeader>
      <div className="px-5 py-3">
        <div
          ref={group}
          role="radiogroup"
          aria-label="Where it runs"
          className="flex flex-col gap-2"
        >
          {CHOICES.map((choice, i) => {
            const state = availability(choice.value);
            const on = choice.value === pick && state.usable;
            const key = `${ids}-${String(i)}`;
            return (
              <button
                key={choice.value}
                type="button"
                role="radio"
                aria-checked={on}
                aria-labelledby={`${key}-t`}
                aria-describedby={`${key}-d`}
                data-value={choice.value}
                tabIndex={choice.value === tabStop ? 0 : -1}
                disabled={!state.usable}
                onClick={() => {
                  onPick(choice.value);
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
                  {choice.title}
                </span>
                <span className="flex flex-wrap justify-end gap-1.5 max-[520px]:col-start-2 max-[520px]:justify-start">
                  {state.reason === undefined ? null : <Pill variant="idle">Not available</Pill>}
                </span>
                <span
                  id={`${key}-d`}
                  className="col-span-2 col-start-2 text-[13px] text-fg-2 max-[520px]:col-span-1"
                >
                  {choice.description}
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
      </div>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="button" variant="primary" disabled={!chosen.usable} onClick={onContinue}>
          Continue
        </Button>
      </DialogFooter>
    </div>
  );
}
