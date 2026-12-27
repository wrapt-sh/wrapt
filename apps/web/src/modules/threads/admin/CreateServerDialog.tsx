import type {
  CloudConnectionOption,
  CreateRunnerServer,
  DigitalOceanSize,
  RunnerPairing,
  RunnerServer,
} from '@wrapt/api-client/platform';
import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  SegmentedControl,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Check, Info, Link as LinkIcon, Lock } from 'lucide-react';
import { useId, useState, type SyntheticEvent } from 'react';
import { problemReason } from '../errors';
import {
  FailureNote,
  NAME_PATTERN,
  NAME_RULE,
  NAME_TAKEN,
  NameField,
  PLACEHOLDER,
  StepList,
  WaitStep,
  headline,
  rememberBurstReturn,
  useOnLaptop,
  useWhenPaired,
  type DigitalOceanReturn,
  type Failure,
  type Via,
} from './CloudParts';
import { BURST_COST_NOTE } from './BurstProviderStep';
import { nextBurstName } from './burst-format';
import { BackButton, Field } from './DialogParts';
import { JoinAddressStep } from './JoinAddressStep';
import { Code } from './PairingParts';
import {
  digitalOceanChoicesQuery,
  runnerServerOptionsQuery,
  runnerServersQuery,
  runnersQuery,
} from './queries';
import { connectDigitalOcean, createRunnerServer, reconnectDigitalOcean } from './requests';
import { serverRefusal } from './runner-copy';
import { Note } from './RunnerParts';
import { useServerPoll, useServerWrite } from './use-servers';

/*
 * The two choices that create a server (OV4d; mockup `crDoForm`, `crDoProgress`, `crAwsForm`,
 * `crWait`): DigitalOcean, which Wrapt creates in the person's account and then follows, and AWS,
 * which Wrapt opens a pre-filled page for. Either can be started as a temporary runner (OV5c,
 * `burst`): the same form with its own title, a line about the cost, the next free `burst-N` as
 * the default name, and `burst: true` in the request.
 */

const SELECT_CLASS =
  'h-control w-full min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';
const ROW_CLASS =
  'flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]';

type OnPending = (pairing: RunnerPairing, via: Via) => void;

/** The `Account` option that offers to connect another account. */
const CONNECT = 'connect';
/** The size picked first when the region offers it (the mockup's default). */
const PREFERRED_SIZE = 's-4vcpu-8gb';
const REAUTH =
  'DigitalOcean no longer accepts this account. It needs to be connected again. Nothing was created.';
const SCOPE_NOTE = {
  org: 'Every administrator can create servers with it.',
  user: 'Only you can use this account. Servers you create with it can be destroyed from Wrapt only by you.',
} as const;
const DO_STEPS = [
  'Creating the server',
  'Installing the runner (a few minutes)',
  'Waiting for it to pair',
] as const;
const DO_STEP_TITLES: readonly string[] = DO_STEPS;
/** On a Wrapt with no stable address the last step is Wrapt dialling the server (mockup `LS_DO_STEPS`). */
const DO_LAPTOP_STEPS: readonly string[] = [DO_STEPS[0], DO_STEPS[1], 'Connecting to the server'];
/** The one port the link uses; the server's `firewall_port` says it when it is set. */
const LINK_PORT = 8097;

/** "Company account: Example Team" / "Your account: Maya Lind": whose account it is. */
const accountLabel = (c: CloudConnectionOption): string =>
  `${c.scope === 'org' ? 'Company account' : 'Your account'}: ${c.label}`;

const BURST_TITLE = 'Start a temporary runner';

/**
 * The name a temporary runner is created with when the field is left empty: the next free
 * `burst-N` among the runners and the servers Wrapt knows (a server still coming up has no runner yet).
 */
function useBurstName(burst: boolean): string {
  const runners = useQuery(runnersQuery());
  const servers = useQuery({ ...runnerServersQuery(), enabled: burst });
  return nextBurstName([
    ...(runners.data?.items ?? []).map((r) => r.name),
    ...(servers.data?.servers ?? []).map((s) => s.name),
  ]);
}

/** A refused create as the mockup's warn note; `reauth` says the account needs connecting again. */
function failureOf(error: unknown, fallback: string): { failure: Failure; reauth: boolean } {
  const reason = problemReason(error) ?? toApiError(error).code;
  const text = serverRefusal(error, fallback);
  if (reason === 'cloud_refused')
    return {
      failure: { text, rest: 'Choose another size or another region. Nothing was created.' },
      reauth: false,
    };
  const headlined =
    reason === 'cloud_reauth_needed' ||
    reason === 'cloud_rate_limited' ||
    reason === 'cloud_unreachable';
  return {
    failure: headlined ? headline(text) : { text },
    reauth: reason === 'cloud_reauth_needed',
  };
}

interface DoValues {
  /** A connection id, or `connect`; `null` until the person chooses (the first usable one then). */
  account: string | null;
  name: string;
  region: string | null;
  size: string | null;
  /** Who a new account is connected for. */
  scope: 'org' | 'user';
}

/**
 * DigitalOcean: the account, the name, the region and the size, then the progress of the server
 * Wrapt creates there. `returned` is the sign-in coming back: the connected account is chosen, or
 * the failure is said.
 */
export function DigitalOceanStep({
  returned,
  burst = false,
  onBack,
  onClose,
  onPending,
}: {
  returned?: DigitalOceanReturn | undefined;
  /** A temporary runner. */
  burst?: boolean;
  onBack: () => void;
  onClose: () => void;
  onPending: OnPending;
}) {
  const [values, setValues] = useState<DoValues>({
    account: returned?.connection ?? null,
    name: '',
    region: null,
    size: null,
    scope: 'org',
  });
  const [created, setCreated] = useState<{ server: RunnerServer; account: string } | null>(null);
  if (created)
    return (
      <DoProgress
        server={created.server}
        account={created.account}
        onBack={() => {
          setCreated(null);
        }}
        onClose={onClose}
        onPending={onPending}
      />
    );
  return (
    <DoForm
      values={values}
      burst={burst}
      change={(patch) => {
        setValues((v) => ({ ...v, ...patch }));
      }}
      signInFailed={returned?.failed === true}
      onCreated={(server, account) => {
        setCreated({ server, account });
      }}
      onBack={onBack}
      onClose={onClose}
    />
  );
}

function DoForm({
  values,
  burst,
  change,
  signInFailed,
  onCreated,
  onBack,
  onClose,
}: {
  values: DoValues;
  burst: boolean;
  change: (patch: Partial<DoValues>) => void;
  signInFailed: boolean;
  onCreated: (server: RunnerServer, account: string) => void;
  onBack: () => void;
  onClose: () => void;
}) {
  const ids = useId();
  const options = useQuery(runnerServerOptionsQuery());
  const runners = useQuery(runnersQuery());
  const defaultName = useBurstName(burst);
  const [local, setLocal] = useState<Failure | null>(null);
  const connections = (options.data?.digitalocean?.connections ?? []).filter(
    (c) => c.state === 'active' || c.state === 'needs_reauth',
  );
  const first = connections.find((c) => c.scope === 'org') ?? connections[0];
  const account =
    values.account !== null &&
    (values.account === CONNECT || connections.some((c) => c.id === values.account))
      ? values.account
      : (first?.id ?? (options.data === undefined ? '' : CONNECT));
  const selected = connections.find((c) => c.id === account);
  const active = selected?.state === 'active';
  const choices = useQuery({ ...digitalOceanChoicesQuery(account), enabled: active });
  const regions = choices.data?.regions ?? [];
  const region = regions.find((r) => r.slug === values.region)?.slug ?? regions[0]?.slug ?? '';
  const offered: readonly DigitalOceanSize[] = (choices.data?.sizes ?? []).filter((s) =>
    s.regions.includes(region),
  );
  const size =
    offered.find((s) => s.slug === values.size)?.slug ??
    offered.find((s) => s.slug === PREFERRED_SIZE)?.slug ??
    offered[0]?.slug ??
    '';

  const create = useServerWrite(
    (body: CreateRunnerServer) => createRunnerServer(body),
    (server) => {
      onCreated(server, selected ? accountLabel(selected) : '');
    },
  );
  const redirect = useServerWrite(
    (start: () => Promise<string>) => start(),
    (url) => {
      window.location.assign(url);
    },
  );

  const createFailure =
    create.isError && !create.stepUpRequired
      ? failureOf(create.error, 'DigitalOcean did not create the server.')
      : null;
  const loadFailure = choices.isError
    ? failureOf(choices.error, 'Could not read the regions and sizes.')
    : null;
  const reauth =
    selected?.state === 'needs_reauth' ||
    createFailure?.reauth === true ||
    loadFailure?.reauth === true;
  const failure: Failure | null =
    local ??
    (selected?.state === 'needs_reauth' ? headline(REAUTH) : null) ??
    createFailure?.failure ??
    loadFailure?.failure ??
    (redirect.isError && !redirect.stepUpRequired
      ? { text: serverRefusal(redirect.error, 'Could not start the DigitalOcean sign-in.') }
      : null);

  const submit = () => {
    setLocal(null);
    if (selected?.state !== 'active') return;
    const typed = values.name.trim();
    const name = typed === '' ? (burst ? defaultName : PLACEHOLDER.digitalocean) : typed;
    if (!NAME_PATTERN.test(name)) {
      setLocal({ text: NAME_RULE });
      return;
    }
    if (runners.data?.items.some((r) => r.name === name) === true) {
      setLocal({ text: NAME_TAKEN });
      return;
    }
    if (region === '' || size === '') return;
    create.mutate({
      provider: 'digitalocean',
      name,
      region,
      size,
      connection: selected.id,
      ...(burst ? { burst: true } : {}),
    });
  };

  return (
    <form
      onSubmit={(event: SyntheticEvent) => {
        event.preventDefault();
        submit();
      }}
      className="flex flex-col"
    >
      <DialogHeader>
        <DialogTitle>{burst ? BURST_TITLE : 'DigitalOcean'}</DialogTitle>
        <DialogDescription>
          {burst
            ? 'DigitalOcean: Wrapt creates the server and installs the runner on it.'
            : 'Wrapt creates the server and installs the runner on it.'}
        </DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        {signInFailed ? (
          <FailureNote
            failure={{
              text: 'DigitalOcean was not connected. Choose Connect DigitalOcean to try again.',
            }}
          />
        ) : null}
        <Field label="Account" htmlFor={`${ids}-account`}>
          <select
            id={`${ids}-account`}
            className={SELECT_CLASS}
            value={account}
            onChange={(e) => {
              change({ account: e.target.value, region: null, size: null });
            }}
          >
            {account === '' ? <option value="">Loading…</option> : null}
            {connections.map((c) => (
              <option key={c.id} value={c.id}>
                {accountLabel(c)}
              </option>
            ))}
            <option value={CONNECT}>Connect DigitalOcean…</option>
          </select>
        </Field>
        {account === CONNECT ? (
          <>
            <div className={ROW_CLASS}>
              <span className="min-w-0 flex-1">Connect it</span>
              <SegmentedControl
                label="Who can use it"
                value={values.scope}
                onValueChange={(scope) => {
                  change({ scope });
                }}
                options={[
                  { value: 'org', label: 'For the company' },
                  { value: 'user', label: 'Just for me' },
                ]}
              />
              <Button
                type="button"
                size="sm"
                variant="primary"
                disabled={redirect.isPending}
                onClick={() => {
                  if (burst) rememberBurstReturn();
                  redirect.mutate(() => connectDigitalOcean(values.scope));
                }}
              >
                Connect DigitalOcean
              </Button>
            </div>
            <Note icon={Lock}>{SCOPE_NOTE[values.scope]}</Note>
          </>
        ) : null}
        <NameField
          choice="digitalocean"
          {...(burst ? { placeholder: defaultName } : {})}
          value={values.name}
          onChange={(name) => {
            change({ name });
          }}
          hint="Also the runner’s name. Lowercase letters, digits and dashes."
        />
        <Field label="Region" htmlFor={`${ids}-region`}>
          <select
            id={`${ids}-region`}
            className={SELECT_CLASS}
            value={region}
            disabled={regions.length === 0}
            onChange={(e) => {
              change({ region: e.target.value });
            }}
          >
            {regions.map((r) => (
              <option key={r.slug} value={r.slug}>
                {`${r.name} (${r.slug})`}
              </option>
            ))}
          </select>
        </Field>
        <div className="flex flex-col gap-1">
          <span className="text-sm font-medium">Size</span>
          <div role="listbox" aria-label="Size" className="flex flex-col gap-1">
            {offered.map((s) => {
              const on = s.slug === size;
              return (
                <button
                  key={s.slug}
                  type="button"
                  role="option"
                  aria-selected={on}
                  onClick={() => {
                    change({ size: s.slug });
                  }}
                  className={`flex w-full items-center gap-3 rounded-lg border px-2.5 py-1.5 text-left text-md hover:bg-hover ${on ? 'border-accent bg-accent-soft shadow-[0_0_0_1px_var(--accent)]' : 'border-line-2'}`}
                >
                  <span className="flex min-w-0 flex-1 flex-col gap-px">
                    <Code>{s.slug}</Code>
                    <span className="text-xs whitespace-normal text-fg-2">
                      {`${String(s.vcpus)} vCPUs · ${String(Math.round(s.memory_mb / 1024))} GB memory · ${String(s.disk_gb)} GB disk`}
                    </span>
                  </span>
                  <span className="flex flex-none flex-col items-end text-[12.5px] whitespace-nowrap">
                    <span>{`$${String(s.price_monthly)} a month`}</span>
                    <span className="text-fg-2">{`$${String(s.price_hourly)} an hour`}</span>
                  </span>
                  {on ? <Icon icon={Check} size={14} className="text-accent-ink" /> : null}
                </button>
              );
            })}
          </div>
        </div>
        {failure ? <FailureNote failure={failure} /> : null}
        {reauth && selected ? (
          <div className="flex">
            <Button
              type="button"
              size="sm"
              variant="primary"
              disabled={redirect.isPending}
              onClick={() => {
                if (burst) rememberBurstReturn();
                redirect.mutate(() => reconnectDigitalOcean(selected.id));
              }}
            >
              Reconnect DigitalOcean
            </Button>
          </div>
        ) : null}
        {create.stepUpPrompt}
        {redirect.stepUpPrompt}
        {burst ? (
          <Note icon={Info} warn>
            {BURST_COST_NOTE}
          </Note>
        ) : null}
      </div>
      <DialogFooter>
        <BackButton onClick={onBack} />
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button
          type="submit"
          variant="primary"
          disabled={create.isPending}
          aria-disabled={!active || create.stepUpRequired ? true : undefined}
        >
          Create server
        </Button>
      </DialogFooter>
    </form>
  );
}

/**
 * Creating <name> (mockup `crDoProgress`): the server is read every three seconds while it moves.
 * When its machine has paired the dialog goes on to Check the fingerprint.
 */
function DoProgress({
  server: created,
  account,
  onBack,
  onClose,
  onPending,
}: {
  server: RunnerServer;
  account: string;
  onBack: () => void;
  onClose: () => void;
  onPending: OnPending;
}) {
  const poll = useServerPoll(created.id);
  const server = poll.data ?? created;
  const onLaptop = useOnLaptop();
  const laptop = onLaptop || server.firewall_port != null;
  const failed = server.state === 'failed';
  const current =
    server.state === 'requested'
      ? 0
      : server.state === 'creating'
        ? 1
        : server.pairing == null
          ? 2
          : DO_STEPS.length;
  useWhenPaired(
    { choice: 'digitalocean', name: server.name, laptop },
    server.pairing?.state === 'pending',
    onPending,
  );
  return (
    <div className="flex flex-col">
      <DialogHeader>
        <DialogTitle>
          Creating <Code>{server.name}</Code>
        </DialogTitle>
        <DialogDescription>{account}</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <StepList
          steps={laptop ? DO_LAPTOP_STEPS : DO_STEP_TITLES}
          current={failed ? -1 : current}
        />
        {failed ? (
          <FailureNote
            failure={{ text: server.error ?? 'DigitalOcean did not create the server.' }}
          />
        ) : laptop ? (
          <>
            <Note icon={Lock}>
              {`Only port ${String(server.firewall_port ?? LINK_PORT)} is open: DigitalOcean’s firewall blocks everything else. Wrapt connects to the server on that port.`}
            </Note>
            <Note icon={Info}>Keep Wrapt open on this computer until the runner pairs.</Note>
          </>
        ) : (
          <Note icon={Info}>
            You can close this. The server keeps setting up, and the runner appears in the list as
            “Waiting for confirmation” once it pairs.
          </Note>
        )}
      </div>
      <DialogFooter>
        {failed ? <BackButton onClick={onBack} /> : null}
        <Button type="button" onClick={onClose}>
          Close
        </Button>
      </DialogFooter>
    </div>
  );
}

/** The mockup's `CR_AWS_REGIONS` and `CR_AWS_TYPES`. */
const AWS_REGIONS: readonly (readonly [string, string])[] = [
  ['eu-west-1', 'Europe (Ireland) eu-west-1'],
  ['us-east-1', 'US East (N. Virginia) us-east-1'],
  ['us-west-2', 'US West (Oregon) us-west-2'],
];
const AWS_TYPES: readonly (readonly [string, string])[] = [
  ['t3.large', '2 vCPUs, 8 GiB memory'],
  ['t3.xlarge', '4 vCPUs, 16 GiB memory'],
  ['m6i.xlarge', '4 vCPUs, 16 GiB memory'],
];

/** AWS opens in its own tab; the link is kept in memory only, as it holds a one-time token. */
const openAws = (link: string) => {
  window.open(link, '_blank', 'noopener,noreferrer');
};

/**
 * AWS (mockup `crAwsForm`, `crWait`): the region, the instance type and the name; Open AWS makes
 * the server record and opens the pre-filled page, then Wrapt waits for the machine to pair.
 */
export function AwsStep({
  burst = false,
  onBack,
  onClose,
  onPending,
}: {
  /** A temporary runner. */
  burst?: boolean;
  onBack: () => void;
  onClose: () => void;
  onPending: OnPending;
}) {
  const ids = useId();
  const defaultName = useBurstName(burst);
  const [region, setRegion] = useState(AWS_REGIONS[0]?.[0] ?? '');
  const [type, setType] = useState(AWS_TYPES[0]?.[0] ?? '');
  const [name, setName] = useState('');
  const [local, setLocal] = useState<Failure | null>(null);
  const [waiting, setWaiting] = useState<{
    name: string;
    link: string | null;
    /** The one-time token's id, when the address is pasted (a Wrapt with no stable address). */
    tokenId: string | null;
  } | null>(null);
  const laptop = useOnLaptop();
  const runners = useQuery(runnersQuery());
  const create = useServerWrite(
    (body: CreateRunnerServer) => createRunnerServer(body),
    (server) => {
      const link = server.aws_link ?? null;
      if (link !== null) openAws(link);
      setWaiting({ name: server.name, link, tokenId: server.join?.token_id ?? null });
    },
  );
  // The address step watches for the pairing itself.
  useWhenPaired(
    { choice: 'aws', name: waiting?.name ?? '' },
    waiting !== null && waiting.tokenId === null,
    onPending,
  );

  if (waiting) {
    const again =
      waiting.link === null ? null : (
        <div className={ROW_CLASS}>
          <span className="min-w-0 flex-1">
            The AWS page is open in another tab. Create the stack there.
          </span>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              if (waiting.link !== null) openAws(waiting.link);
            }}
          >
            Open AWS again
          </Button>
        </div>
      );
    return waiting.tokenId === null ? (
      <WaitStep
        title="AWS"
        name={waiting.name}
        line="Waiting for the server to pair. The link works for 60 minutes."
        onClose={onClose}
      >
        {again}
      </WaitStep>
    ) : (
      <JoinAddressStep
        choice="aws"
        name={waiting.name}
        tokenId={waiting.tokenId}
        onClose={onClose}
        onPending={onPending}
      >
        {again}
      </JoinAddressStep>
    );
  }

  const submit = () => {
    setLocal(null);
    const typed = name.trim();
    const chosen = typed === '' ? (burst ? defaultName : PLACEHOLDER.aws) : typed;
    if (!NAME_PATTERN.test(chosen)) {
      setLocal({ text: NAME_RULE });
      return;
    }
    if (runners.data?.items.some((r) => r.name === chosen) === true) {
      setLocal({ text: NAME_TAKEN });
      return;
    }
    create.mutate({
      provider: 'aws',
      name: chosen,
      region,
      instance_type: type,
      ...(burst ? { burst: true } : {}),
    });
  };
  const failure: Failure | null =
    local ??
    (create.isError && !create.stepUpRequired
      ? { text: serverRefusal(create.error, 'Could not create the server.') }
      : null);

  return (
    <form
      onSubmit={(event: SyntheticEvent) => {
        event.preventDefault();
        submit();
      }}
      className="flex flex-col"
    >
      <DialogHeader>
        <DialogTitle>{burst ? BURST_TITLE : 'AWS'}</DialogTitle>
        <DialogDescription>
          {burst
            ? 'AWS: Wrapt opens AWS with everything filled in.'
            : 'Wrapt opens AWS with everything filled in.'}
        </DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-3 px-5 py-3">
        <Field label="Region" htmlFor={`${ids}-region`}>
          <select
            id={`${ids}-region`}
            className={SELECT_CLASS}
            value={region}
            onChange={(e) => {
              setRegion(e.target.value);
            }}
          >
            {AWS_REGIONS.map(([slug, label]) => (
              <option key={slug} value={slug}>
                {label}
              </option>
            ))}
          </select>
        </Field>
        <Field label="Instance type" htmlFor={`${ids}-type`}>
          <select
            id={`${ids}-type`}
            className={SELECT_CLASS}
            value={type}
            onChange={(e) => {
              setType(e.target.value);
            }}
          >
            {AWS_TYPES.map(([slug, label]) => (
              <option key={slug} value={slug}>
                {`${slug} · ${label}`}
              </option>
            ))}
          </select>
        </Field>
        <NameField
          choice="aws"
          {...(burst ? { placeholder: defaultName } : {})}
          value={name}
          onChange={setName}
          hint="Also the runner’s name. Lowercase letters, digits and dashes."
        />
        {failure ? <FailureNote failure={failure} /> : null}
        <Note icon={Lock}>
          AWS opens in a new tab with the stack ready to create. You sign in to AWS and review it
          there. Wrapt never gets access to your AWS account. The link holds a one-time token that
          works for 60 minutes.
          {laptop
            ? ` Wrapt connects to the server on port ${String(LINK_PORT)}; the stack opens only that port.`
            : ''}
        </Note>
        {burst ? (
          <Note icon={Info} warn>
            {BURST_COST_NOTE}
          </Note>
        ) : null}
        {create.stepUpPrompt}
      </div>
      <DialogFooter>
        <BackButton onClick={onBack} />
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" disabled={create.isPending}>
          <Icon icon={LinkIcon} size={14} />
          Open AWS
        </Button>
      </DialogFooter>
    </form>
  );
}
