import { Button, Checkbox, Icon } from '@wrapt/ui';
import { ArrowDownToLine, Link as LinkIcon } from 'lucide-react';
import { useId, useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { downloadBlob } from '@/shell/download';
import { WriteGate } from '@/shell/states/WriteGate';
import { fetchSetupFile, type MoveServer, type MoveServerCreated } from './api';
import { NAME_PATTERN, NAME_RULE } from './DoServer';
import type { FlowContext } from './flow';
import { CodeBlock, Field, Mono, SELECT_CLASS, TextField } from './parts';
import { useCreateServer } from './queries';
import { ServerProgress } from './ServerProgress';
import { Fine, Note, Panel } from './ui';
import { AddressSection, addressOf, DEFAULT_ADDRESS, type AddressValue } from './Where';

/** AWS opens in its own tab; the link holds a one-time hash and is kept in memory only. */
const openAws = (link: string) => {
  window.open(link, '_blank', 'noopener,noreferrer');
};

const AWS_REGIONS: readonly (readonly [string, string])[] = [
  ['eu-west-1', 'Europe (Ireland) eu-west-1'],
  ['us-east-1', 'US East (N. Virginia) us-east-1'],
  ['us-west-2', 'US West (Oregon) us-west-2'],
];
const AWS_TYPES: readonly (readonly [string, string])[] = [
  ['t3.xlarge', '4 vCPUs, 16 GiB memory'],
  ['m6i.xlarge', '4 vCPUs, 16 GiB memory'],
  ['m6i.2xlarge', '8 vCPUs, 32 GiB memory'],
];

/** The server's name where the form has no name field: from its address, in the name rule. */
export function nameFromHost(host: string): string {
  const slug = host
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  const named = /^[a-z]/.test(slug) ? slug : `wrapt-${slug}`;
  return named.slice(0, 40).replace(/-+$/, '');
}

interface Common {
  ctx: FlowContext;
  onBack: () => void;
  onReview: () => void;
  onForget: () => void;
  onCreated: (server: MoveServer) => void;
  /** The server was forgotten: back to "Where should Wrapt go?". */
  onStartOver: () => void;
}

/** The two-names line of the waiting steps: where to point them. */
const Points = ({ host, where }: { host: string; where: string }) => (
  <Fine>
    Point <Mono>{host}</Mono> and <Mono>files.{host}</Mono> at {where}.
  </Fine>
);

function Actions({ children }: { children: ReactNode }) {
  return <div className="flex flex-wrap items-center gap-2">{children}</div>;
}

/** AWS (mockup `mvsAwsForm`): region, instance type, name and address; Open AWS; then the wait. */
export function AwsForm({ ctx, onBack, onReview, onForget, onCreated, onStartOver }: Common) {
  const ids = useId();
  const [region, setRegion] = useState(AWS_REGIONS[0]?.[0] ?? '');
  const [type, setType] = useState(AWS_TYPES[0]?.[0] ?? '');
  const [name, setName] = useState('');
  const [address, setAddress] = useState<AddressValue>(DEFAULT_ADDRESS);
  const [local, setLocal] = useState<string | null>(null);
  const [created, setCreated] = useState<{ server: MoveServer; link: string | null } | null>(null);
  const create = useCreateServer();

  if (created !== null) {
    const { server, link } = created;
    return (
      <ServerProgress
        initial={server}
        ctx={ctx}
        onBack={() => {
          setCreated(null);
        }}
        onForget={onForget}
        onReview={onReview}
        onStartOver={onStartOver}
        extra={
          <div className="flex flex-wrap items-center gap-2 text-[13px]">
            <span className="min-w-0 flex-1 text-fg-2">
              Read the address to point your name at in the stack’s Outputs (<Mono>PublicIp</Mono>
              ).
            </span>
            {link === null ? null : (
              <Button
                size="sm"
                onClick={() => {
                  openAws(link);
                }}
              >
                Open AWS again
              </Button>
            )}
          </div>
        }
      />
    );
  }

  const submit = () => {
    setLocal(null);
    const typed = name.trim();
    const chosen = typed === '' ? 'wrapt-home' : typed;
    if (!NAME_PATTERN.test(chosen)) {
      setLocal(NAME_RULE);
      return;
    }
    const where = addressOf(address, false);
    if (typeof where === 'string') {
      setLocal(where);
      return;
    }
    create.mutate(
      { provider: 'aws', name: chosen, region, instance_type: type, address: where },
      {
        onSuccess: (result: MoveServerCreated) => {
          ctx.ok();
          const link = result.aws_link ?? null;
          if (link !== null) openAws(link);
          onCreated(result);
          setCreated({ server: result, link });
        },
        onError: ctx.fail('create the server'),
      },
    );
  };

  return (
    <Panel title="AWS" hint="Wrapt opens AWS with everything filled in">
      <Field label="Region" htmlFor={`${ids}-region`}>
        <select
          id={`${ids}-region`}
          className={SELECT_CLASS}
          value={region}
          onChange={(event) => {
            setRegion(event.target.value);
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
          onChange={(event) => {
            setType(event.target.value);
          }}
        >
          {AWS_TYPES.map(([slug, label]) => (
            <option key={slug} value={slug}>
              {`${slug} · ${label}`}
            </option>
          ))}
        </select>
      </Field>
      <TextField
        label="Name"
        value={name}
        placeholder="wrapt-home"
        hint="The stack and the server are called this. Lowercase letters, digits and dashes."
        onChange={setName}
      />
      <AddressSection value={address} onChange={setAddress} allowHome={false} />
      <Note>
        AWS opens in a new tab with the stack ready to create. You sign in to AWS and review it
        there. Wrapt never gets access to your AWS account.
      </Note>
      {local === null ? null : <Note tone="warn">{local}</Note>}
      <Actions>
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || create.isPending || ctx.busy}
              onClick={submit}
            >
              <Icon icon={LinkIcon} size={14} />
              Open AWS
            </Button>
          )}
        </WriteGate>
      </Actions>
    </Panel>
  );
}

/** The file name the Helm line reads, from the line itself. */
export function setupFileName(helm: string): string {
  return /--set-file\s+\S+=(\S+)/.exec(helm)?.[1] ?? 'setup-token.sha256';
}

/** Kubernetes (mockup `mvsK8sForm`): address and database, the Helm line with its file, the wait. */
export function KubernetesForm({
  ctx,
  onBack,
  onReview,
  onForget,
  onCreated,
  onStartOver,
}: Common) {
  const dbId = useId();
  const [address, setAddress] = useState<AddressValue>(DEFAULT_ADDRESS);
  const [db, setDb] = useState<'cluster' | 'external'>('cluster');
  const [local, setLocal] = useState<string | null>(null);
  const [created, setCreated] = useState<MoveServerCreated | null>(null);
  const [phase, setPhase] = useState<'form' | 'cmd' | 'wait'>('form');
  const create = useCreateServer();

  if (created !== null && phase === 'wait') {
    return (
      <ServerProgress
        initial={created}
        ctx={ctx}
        onBack={() => {
          setPhase('cmd');
        }}
        onForget={onForget}
        onReview={onReview}
        onStartOver={onStartOver}
        extra={
          <Points
            host={created.address.replace(/^https?:\/\//, '')}
            where="your cluster’s ingress address"
          />
        }
      />
    );
  }
  if (created !== null && phase === 'cmd') {
    const helm = created.helm ?? '';
    const file = setupFileName(helm);
    return (
      <Panel title="Kubernetes" hint="One Helm command for your cluster">
        <CodeBlock
          label="Helm"
          text={helm}
          extra={
            <WriteGate>
              {(disabled) => (
                <Button
                  size="sm"
                  disabled={disabled || ctx.busy}
                  onClick={() => {
                    void fetchSetupFile(created.id).then(
                      (blob) => {
                        downloadBlob(blob, file);
                        notify({ title: 'Setup file downloaded' });
                      },
                      () => {
                        notify({ title: "Couldn't download the setup file" });
                      },
                    );
                  }}
                >
                  <Icon icon={ArrowDownToLine} size={13} />
                  Download the setup file
                </Button>
              )}
            </WriteGate>
          }
        />
        <Fine>
          Run it in the folder with the setup file <Mono>{file}</Mono>.
          {db === 'external' ? (
            <>
              {' '}
              The secret <Mono>wrapt-database</Mono> in the namespace <Mono>wrapt</Mono> holds your
              PostgreSQL URL under the keys <Mono>url</Mono> and <Mono>migrator-url</Mono>.
            </>
          ) : null}
        </Fine>
        <Note>The setup file holds a one-time code. Keep it out of shared folders.</Note>
        <Actions>
          <Button
            onClick={() => {
              setPhase('form');
            }}
          >
            Back
          </Button>
          <Button
            variant="primary"
            onClick={() => {
              setPhase('wait');
            }}
          >
            I have run it
          </Button>
        </Actions>
      </Panel>
    );
  }

  const submit = () => {
    setLocal(null);
    const where = addressOf(address, false);
    if (typeof where === 'string') {
      setLocal(where);
      return;
    }
    if (created !== null) {
      setPhase('cmd');
      return;
    }
    create.mutate(
      {
        provider: 'kubernetes',
        name: nameFromHost(where.host),
        address: where,
        database: db,
      },
      {
        onSuccess: (result) => {
          ctx.ok();
          onCreated(result);
          setCreated(result);
          setPhase('cmd');
        },
        onError: ctx.fail('create the Helm command'),
      },
    );
  };

  return (
    <Panel title="Kubernetes" hint="One Helm command for your cluster">
      <AddressSection value={address} onChange={setAddress} allowHome={false} />
      <Field label="Database" htmlFor={dbId}>
        <select
          id={dbId}
          className={SELECT_CLASS}
          value={db}
          onChange={(event) => {
            setDb(event.target.value === 'external' ? 'external' : 'cluster');
          }}
        >
          <option value="cluster">In the cluster</option>
          <option value="external">My own PostgreSQL</option>
        </select>
        {db === 'external' ? (
          <Fine>
            Put its URL in a secret named <Mono>wrapt-database</Mono> in the namespace{' '}
            <Mono>wrapt</Mono>, under the keys <Mono>url</Mono> and <Mono>migrator-url</Mono> (the
            same URL in both is fine), before you run the command. It is never in the command.
          </Fine>
        ) : null}
      </Field>
      {local === null ? null : <Note tone="warn">{local}</Note>}
      <Actions>
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || create.isPending || ctx.busy}
              onClick={submit}
            >
              Create the Helm command
            </Button>
          )}
        </WriteGate>
      </Actions>
    </Panel>
  );
}

/** Your own server (mockup `mvsOwnForm`): the address, the one command, then the wait. */
export function OwnServerForm({ ctx, onBack, onReview, onForget, onCreated, onStartOver }: Common) {
  const [address, setAddress] = useState<AddressValue>(DEFAULT_ADDRESS);
  const [local, setLocal] = useState<string | null>(null);
  const [created, setCreated] = useState<MoveServerCreated | null>(null);
  const [phase, setPhase] = useState<'form' | 'cmd' | 'wait'>('form');
  const create = useCreateServer();

  if (created !== null && phase === 'wait') {
    const host = created.address.replace(/^https?:\/\//, '');
    return (
      <ServerProgress
        initial={created}
        ctx={ctx}
        onBack={() => {
          setPhase('cmd');
        }}
        onForget={onForget}
        onReview={onReview}
        onStartOver={onStartOver}
        extra={
          created.address_kind === 'home_network' ? (
            <Fine>
              The server answers on your home network. This computer must be on that network.
            </Fine>
          ) : (
            <Points host={host} where="the server’s address" />
          )
        }
      />
    );
  }
  if (created !== null && phase === 'cmd') {
    return (
      <Panel title="Your own server" hint="One command to run on your server">
        <CodeBlock label="Command" text={created.install_command ?? ''} />
        <Fine>
          {created.address_kind === 'home_network'
            ? 'Run this once on the server. It installs Docker and Wrapt, prints a fingerprint, and waits for this computer.'
            : 'Run this once on the server. It installs Docker and Wrapt and waits for this computer.'}
        </Fine>
        <Actions>
          <Button
            onClick={() => {
              setPhase('form');
            }}
          >
            Back
          </Button>
          <Button
            variant="primary"
            onClick={() => {
              setPhase('wait');
            }}
          >
            I have run it
          </Button>
        </Actions>
      </Panel>
    );
  }

  const submit = () => {
    setLocal(null);
    const where = addressOf(address, true);
    if (typeof where === 'string') {
      setLocal(where);
      return;
    }
    if (created !== null) {
      setPhase('cmd');
      return;
    }
    create.mutate(
      { provider: 'own', name: nameFromHost(where.host), address: where },
      {
        onSuccess: (result) => {
          ctx.ok();
          onCreated(result);
          setCreated(result);
          setPhase('cmd');
        },
        onError: ctx.fail('create the command'),
      },
    );
  };

  return (
    <Panel title="Your own server" hint="One command to run on your server">
      <AddressSection value={address} onChange={setAddress} allowHome />
      {local === null ? null : <Note tone="warn">{local}</Note>}
      <Actions>
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || create.isPending || ctx.busy}
              onClick={submit}
            >
              Create the command
            </Button>
          )}
        </WriteGate>
      </Actions>
    </Panel>
  );
}

/** An `https` address on the person's own network: a private address or a local name. */
export function isHomeNetworkAddress(link: string): boolean {
  let url: URL;
  try {
    url = new URL(link);
  } catch {
    return false;
  }
  if (url.protocol !== 'https:') return false;
  const host = url.hostname.toLowerCase();
  if (/\.(local|lan)$/.test(host) || host.endsWith('.home.arpa')) return true;
  const v4 = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host);
  if (v4 !== null) {
    const a = Number(v4[1]);
    const b = Number(v4[2]);
    return (
      a === 10 ||
      a === 127 ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      (a === 169 && b === 254)
    );
  }
  return host === '[::1]' || /^\[(fc|fd|fe80)/.test(host);
}

/**
 * "A server you already set up" (mockup `mvsPaste`): the setup link, with Back and the tick "This
 * server is on my home network", which is sent only for a private `https` address.
 */
export function PasteStep({
  busy,
  onBack,
  onConnect,
}: {
  busy: boolean;
  onBack: () => void;
  onConnect: (link: string, homeNetwork: boolean) => void;
}) {
  const [link, setLink] = useState('');
  const [home, setHome] = useState(false);
  const homeSent = home && isHomeNetworkAddress(link.trim());
  return (
    <Panel title="A server you already set up" hint="Connect to the server">
      <div className="flex flex-col gap-1.5">
        <label htmlFor="move-link" className="text-md font-medium">
          Setup link from the server
        </label>
        <input
          id="move-link"
          value={link}
          placeholder="https://wrapt.example/setup#token=…"
          autoComplete="off"
          spellCheck={false}
          className="h-control w-full rounded-sm border border-line-control bg-surface px-2 font-mono text-md text-fg outline-none focus-visible:border-accent focus-visible:[box-shadow:var(--ring-focus)]"
          onChange={(event) => {
            setLink(event.target.value);
          }}
        />
        <Fine>
          Install Wrapt on the server with <code>wrapt server up</code> and paste the setup link it
          printed. The server must be new: nothing set up on it yet.
        </Fine>
      </div>
      <div className="flex items-center gap-2 text-md">
        <Checkbox
          aria-labelledby="move-home-label"
          checked={home}
          onCheckedChange={(next) => {
            setHome(next);
          }}
        />
        <span id="move-home-label">This server is on my home network</span>
      </div>
      {home && !homeSent && link.trim() !== '' ? (
        <Note>
          This applies only to an https address on your own network: a private address or a .local
          name.
        </Note>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || busy || link.trim() === ''}
              onClick={() => {
                onConnect(link.trim(), homeSent);
              }}
            >
              Connect
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}
