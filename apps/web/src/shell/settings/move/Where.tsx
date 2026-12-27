import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, type ReactNode } from 'react';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import type { MoveChoiceKind, MoveServerAddress, MoveTargetChoice } from './api';
import { Chip, TextField } from './parts';
import { moveTargetsQuery } from './queries';
import { Fine, Note } from './ui';

/** A radio card of the mockup (`.ob-fr-opt`): a title, a description and, when off, why. */
export function RadioCard({
  title,
  description,
  checked,
  disabled,
  chip,
  reason,
  onSelect,
}: {
  title: ReactNode;
  description: ReactNode;
  checked: boolean;
  disabled?: boolean;
  chip?: ReactNode;
  /** Why the card cannot be chosen, in plain words; shown instead of the description. */
  reason?: string | undefined;
  onSelect: () => void;
}) {
  const id = useId();
  return (
    <button
      type="button"
      role="radio"
      aria-checked={checked}
      aria-labelledby={`${id}-t`}
      aria-describedby={`${id}-d`}
      disabled={disabled === true}
      onClick={onSelect}
      className={`grid w-full grid-cols-[18px_minmax(0,1fr)_auto] items-start gap-x-3 gap-y-1 rounded-[10px] border bg-surface px-3.5 py-3 text-left enabled:hover:bg-sunken disabled:cursor-not-allowed disabled:opacity-60 max-[520px]:grid-cols-[18px_minmax(0,1fr)] ${
        checked ? 'border-fg shadow-[inset_0_0_0_1px_var(--fg)]' : 'border-line'
      }`}
    >
      <span
        aria-hidden="true"
        className={`mt-0.5 size-4 rounded-full ${checked ? 'border-[5px] border-fg' : 'border-[1.5px] border-line-2'}`}
      />
      <span id={`${id}-t`} className="font-semibold">
        {title}
      </span>
      <span className="flex flex-wrap justify-end gap-1.5 max-[520px]:col-start-2 max-[520px]:justify-start">
        {chip}
      </span>
      <span
        id={`${id}-d`}
        className="col-span-2 col-start-2 text-[13px] text-fg-2 max-[520px]:col-span-1"
      >
        {reason ?? description}
      </span>
    </button>
  );
}

interface Card {
  choice: MoveChoiceKind;
  title: string;
  description: string;
}

const SERVER_CARDS: readonly Card[] = [
  {
    choice: 'digitalocean',
    title: 'DigitalOcean',
    description: 'Wrapt creates a server in your DigitalOcean account',
  },
  {
    choice: 'aws',
    title: 'AWS',
    description: 'Opens AWS with our template filled in; you press Create',
  },
  { choice: 'kubernetes', title: 'Kubernetes', description: 'One Helm command for your cluster' },
  {
    choice: 'own_server',
    title: 'Your own server',
    description: 'One command to run on your server',
  },
  { choice: 'existing', title: 'A server you already set up', description: 'Paste its setup link' },
  {
    choice: 'paired_machine',
    title: 'A paired machine',
    description: 'A machine already paired as a runner becomes Wrapt’s home',
  },
];

const COMPUTER_CARDS: readonly Card[] = [
  {
    choice: 'computer',
    title: 'To a computer',
    description: 'Bring this Wrapt back to a computer. The computer starts the connection.',
  },
  { choice: 'existing', title: 'A server you already set up', description: 'Paste its setup link' },
];

const LEAD_SERVER =
  'Move this Wrapt, with its people, files and threads, to a server you run. Pick where it should go.';
const LEAD_COMPUTER = 'This Wrapt runs on a server. Move it to a computer, or to another server.';

/**
 * "Where should Wrapt go?" (mockup `mvsWhere`): the choice cards with their unavailable reasons
 * as `GET /admin/move/targets` gives them, and Continue. A Wrapt that runs on a server offers
 * "To a computer" and "A server you already set up".
 */
export function WhereStep({
  pick,
  onPick,
  onContinue,
}: {
  pick: MoveChoiceKind | null;
  onPick: (choice: MoveChoiceKind) => void;
  onContinue: () => void;
}) {
  const { api } = useShellServices();
  const targets = useQuery(moveTargetsQuery(api));
  if (targets.isPending) return <LoadingState label="Loading the choices" />;
  if (targets.isError) {
    return (
      <ErrorState
        title="Couldn't load the choices"
        onRetry={() => {
          void targets.refetch();
        }}
      >
        Check your connection and try again.
      </ErrorState>
    );
  }
  const found = (choice: MoveChoiceKind): MoveTargetChoice | undefined =>
    targets.data.choices.find((c) => c.choice === choice);
  const onServer = targets.data.runs_on_server;
  const cards = onServer ? COMPUTER_CARDS : SERVER_CARDS;
  const usable = (card: Card): boolean => found(card.choice)?.available === true;
  const chosen = pick !== null && cards.some((c) => c.choice === pick && usable(c));
  return (
    <div className="flex flex-col gap-3.5">
      <p className="m-0 text-md text-fg-2">
        {targets.data.runs_on_server ? LEAD_COMPUTER : LEAD_SERVER}
      </p>
      <div role="radiogroup" aria-label="Where should Wrapt go?" className="flex flex-col gap-2">
        {cards.map((card) => {
          const state = found(card.choice);
          const available = state?.available === true;
          const later = state?.code === 'coming_later';
          const why = available ? undefined : (state?.reason ?? 'Not available here.');
          return (
            <RadioCard
              key={card.choice}
              title={card.title}
              description={later ? `${card.description}. Coming later.` : card.description}
              checked={available && pick === card.choice}
              disabled={!available}
              chip={
                available ? undefined : later ? (
                  <Chip>Coming later</Chip>
                ) : (
                  <Chip tone="warn">Not available</Chip>
                )
              }
              reason={later ? undefined : why}
              onSelect={() => {
                onPick(card.choice);
              }}
            />
          );
        })}
      </div>
      <div>
        <Button variant="primary" disabled={!chosen} onClick={onContinue}>
          Continue
        </Button>
      </div>
    </div>
  );
}

/** What the Address section holds while it is edited. */
export interface AddressValue {
  kind: 'domain' | 'home_network';
  domain: string;
  /** The name on the home network, for Home network only. */
  home: string;
  /** The second name for files, typed when the home-network host is an IPv4 address. */
  filesHost: string;
}

export const DEFAULT_ADDRESS: AddressValue = {
  kind: 'domain',
  domain: '',
  home: 'wrapt-box.local',
  filesHost: '',
};

const HOME_WHY = 'Only for a server on your home network: choose Your own server.';
export const HOST = /^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$/i;
const IPV4 = /^\d{1,3}(\.\d{1,3}){3}$/;

/** Whether the host is an IPv4 address: Wrapt then needs a second name for its files. */
export const isIpv4 = (host: string): boolean => IPV4.test(host);

const FILES_NAME = 'Give a name for the files address too, such as files.wrapt.lan.';

/** The address for the create body, or the sentence saying what is wrong with it. */
export function addressOf(value: AddressValue, allowHome: boolean): MoveServerAddress | string {
  if (value.kind === 'home_network' && allowHome) {
    const host = value.home.trim().toLowerCase();
    if (!HOST.test(host)) return 'Type the name on your home network, such as wrapt-box.local.';
    if (!isIpv4(host)) return { kind: 'home_network', host };
    const filesHost = value.filesHost.trim().toLowerCase();
    if (!HOST.test(filesHost) || isIpv4(filesHost) || filesHost === host) return FILES_NAME;
    return { kind: 'home_network', host, files_host: filesHost };
  }
  const host = value.domain.trim().toLowerCase();
  if (host === '') return 'Type the domain name the server will answer at.';
  if (!HOST.test(host) || !host.includes('.'))
    return 'Type the name only, such as wrapt.example.com, with no https:// and no path.';
  return { kind: 'domain', host };
}

/**
 * "Address" (mockup `mvsAddress`): your own domain, home network only (your own server only) and
 * a free name on wrapt.sh (coming later).
 */
export function AddressSection({
  value,
  onChange,
  allowHome,
  machine,
}: {
  value: AddressValue;
  onChange: (value: AddressValue) => void;
  allowHome: boolean;
  /**
   * A paired machine becomes Wrapt's home: its home-network line says "The machine answers at",
   * and the name is typed only when Wrapt does not know the machine's address (`host` null).
   */
  machine?: { host: string | null };
}) {
  const kind = value.kind === 'home_network' && !allowHome ? 'domain' : value.kind;
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-md font-medium">Address</span>
      <div role="radiogroup" aria-label="Address" className="flex flex-col gap-2">
        <RadioCard
          title="Your own domain"
          description="A name you control, such as wrapt.northwind.example"
          checked={kind === 'domain'}
          onSelect={() => {
            onChange({ ...value, kind: 'domain' });
          }}
        />
        {kind === 'domain' ? (
          <div className="ml-[30px]">
            <TextField
              label="Domain name"
              value={value.domain}
              placeholder="wrapt.northwind.example"
              hint="You point this name at the server; Wrapt shows the address and waits for it"
              onChange={(domain) => {
                onChange({ ...value, domain });
              }}
            />
          </div>
        ) : null}
        <RadioCard
          title="Home network only"
          description="The server answers at a private address or a .local name"
          checked={kind === 'home_network'}
          disabled={!allowHome}
          reason={allowHome ? undefined : HOME_WHY}
          onSelect={() => {
            onChange({ ...value, kind: 'home_network' });
          }}
        />
        {kind === 'home_network' ? (
          <div className="flex flex-col gap-2">
            <Note tone="warn">
              Enough for one person on this network, not for a team. Each browser asks once to trust
              the server’s certificate. Passkeys and Google sign-in need a public name: use your own
              domain for those.
            </Note>
            {machine?.host == null ? (
              <TextField
                label="Name on your network"
                value={value.home}
                placeholder="wrapt-box.local"
                onChange={(home) => {
                  onChange({ ...value, home });
                }}
              />
            ) : null}
            {isIpv4(value.home.trim()) ? (
              <TextField
                label="Files name on your network"
                value={value.filesHost}
                placeholder="files.wrapt.lan"
                hint="Wrapt serves files at a second name. Point it at this machine on your network."
                onChange={(filesHost) => {
                  onChange({ ...value, filesHost });
                }}
              />
            ) : null}
            <Fine>
              {machine === undefined ? 'The server answers at ' : 'The machine answers at '}
              <code className="font-mono">https://{value.home.trim()}</code>
            </Fine>
          </div>
        ) : null}
        <RadioCard
          title="A free name on wrapt.sh"
          description="A name Wrapt gives you"
          checked={false}
          disabled
          chip={<Chip>Coming later</Chip>}
          onSelect={() => undefined}
        />
      </div>
    </div>
  );
}
