import { Button, Icon, SegmentedControl } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Check } from 'lucide-react';
import { useId, useState } from 'react';
import { appLocation } from '@/boot/location';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveCloudConnection, MoveServer } from './api';
import { formatBytes } from './EstimateCard';
import type { DigitalOceanReturn, FlowContext } from './flow';
import { Chip, Field, Mono, SELECT_CLASS, TextField } from './parts';
import {
  moveDigitalOceanChoicesQuery,
  moveErrorMessage,
  moveTargetsQuery,
  useConnectDigitalOcean,
  useCreateServer,
} from './queries';
import { DEFAULT_ADDRESS, AddressSection, addressOf, type AddressValue } from './Where';
import { Fine, Note, Panel } from './ui';

export const NAME_PATTERN = /^[a-z][a-z0-9-]{0,39}$/;
export const NAME_RULE =
  'Use lowercase letters, digits and dashes, starting with a letter (up to 40).';
const CONNECT = 'connect';
const PLACEHOLDER = 'wrapt-home';
const SCOPE_NOTE = {
  org: 'Every administrator can create servers with it.',
  user: 'Only you can use this account. Servers you create with it can be destroyed from Wrapt only by you.',
} as const;
const REAUTH =
  'DigitalOcean no longer accepts this account. It needs to be connected again. Nothing was created.';

/** "Company account: Example Team" / "Your account: Maya Lind": whose account it is. */
export const accountLabel = (c: MoveCloudConnection): string =>
  `${c.scope === 'org' ? 'Company account' : 'Your account'}: ${c.label}`;

/** A browser address a sign-in may send the person to: only a web address is ever opened. */
const isWebAddress = (url: string): boolean => /^https?:\/\//.test(url);

/**
 * DigitalOcean (mockup `mvsDoForm`): the account, the name, the region and the size, the shared
 * Address section, and Create server. `returned` is the sign-in coming back to this page.
 */
export function DigitalOceanForm({
  returned,
  ctx,
  onBack,
  onCreated,
}: {
  returned: DigitalOceanReturn | null;
  ctx: FlowContext;
  onBack: () => void;
  onCreated: (server: MoveServer, account: string) => void;
}) {
  const { api } = useShellServices();
  const ids = useId();
  const targets = useQuery(moveTargetsQuery(api));
  const [account, setAccount] = useState<string | null>(returned?.connection ?? null);
  const [scope, setScope] = useState<'org' | 'user'>('org');
  const [name, setName] = useState('');
  const [region, setRegion] = useState<string | null>(null);
  const [size, setSize] = useState<string | null>(null);
  const [address, setAddress] = useState<AddressValue>(DEFAULT_ADDRESS);
  const [local, setLocal] = useState<string | null>(null);
  const create = useCreateServer();
  const connect = useConnectDigitalOcean();

  const connections = (targets.data?.digitalocean?.connections ?? []).filter(
    (c) => c.state === 'active' || c.state === 'needs_reauth',
  );
  const first = connections.find((c) => c.scope === 'org') ?? connections[0];
  const chosen =
    account !== null && (account === CONNECT || connections.some((c) => c.id === account))
      ? account
      : (first?.id ?? (targets.data === undefined ? '' : CONNECT));
  const selected = connections.find((c) => c.id === chosen);
  const active = selected?.state === 'active';
  const choices = useQuery({
    ...moveDigitalOceanChoicesQuery(api, selected?.id ?? ''),
    enabled: active,
  });
  const regions = choices.data?.regions ?? [];
  const regionSlug = regions.find((r) => r.slug === region)?.slug ?? regions[0]?.slug ?? '';
  const offered = (choices.data?.sizes ?? []).filter((s) => s.regions.includes(regionSlug));
  const sizeSlug =
    offered.find((s) => s.slug === size)?.slug ??
    offered.find((s) => s.recommended)?.slug ??
    offered[0]?.slug ??
    '';
  const needsReconnect = selected?.state === 'needs_reauth';
  const shown =
    local ??
    (needsReconnect ? REAUTH : null) ??
    (choices.isError ? moveErrorMessage(choices.error, 'read the regions and sizes') : null);

  const submit = () => {
    setLocal(null);
    if (!active) return;
    const typed = name.trim();
    const server = typed === '' ? PLACEHOLDER : typed;
    if (!NAME_PATTERN.test(server)) {
      setLocal(NAME_RULE);
      return;
    }
    const where = addressOf(address, false);
    if (typeof where === 'string') {
      setLocal(where);
      return;
    }
    if (regionSlug === '' || sizeSlug === '') return;
    create.mutate(
      {
        provider: 'digitalocean',
        name: server,
        region: regionSlug,
        size: sizeSlug,
        connection: selected.id,
        address: where,
      },
      {
        onSuccess: (created) => {
          ctx.ok();
          onCreated(created, accountLabel(selected));
        },
        onError: ctx.fail('create the server'),
      },
    );
  };

  return (
    <Panel title="DigitalOcean" hint="Wrapt creates the server and installs Wrapt on it">
      {returned?.failed === true ? (
        <Note tone="warn">
          DigitalOcean was not connected. Choose Connect DigitalOcean to try again.
        </Note>
      ) : null}
      <Field label="Account" htmlFor={`${ids}-account`}>
        <select
          id={`${ids}-account`}
          className={SELECT_CLASS}
          value={chosen}
          onChange={(event) => {
            setAccount(event.target.value);
            setRegion(null);
            setSize(null);
          }}
        >
          {chosen === '' ? <option value="">Loading…</option> : null}
          {connections.map((c) => (
            <option key={c.id} value={c.id}>
              {accountLabel(c)}
            </option>
          ))}
          <option value={CONNECT}>Connect DigitalOcean…</option>
        </select>
      </Field>
      {chosen === CONNECT ? (
        <>
          <div className="flex flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]">
            <span className="min-w-0 flex-1">Connect it</span>
            <SegmentedControl
              label="Who can use it"
              value={scope}
              onValueChange={setScope}
              options={[
                { value: 'org', label: 'For the company' },
                { value: 'user', label: 'Just for me' },
              ]}
            />
            <WriteGate>
              {(disabled) => (
                <Button
                  size="sm"
                  variant="primary"
                  disabled={disabled || connect.isPending}
                  onClick={() => {
                    connect.mutate(
                      { scope, returnTo: ctx.returnTo },
                      {
                        onSuccess: (result) => {
                          ctx.ok();
                          // The sign-in opens in this tab and comes back to this page.
                          if (result.kind === 'oauth' && isWebAddress(result.start.authorize_url))
                            appLocation().assign(result.start.authorize_url);
                        },
                        onError: ctx.fail('start the DigitalOcean sign-in'),
                      },
                    );
                  }}
                >
                  Connect DigitalOcean
                </Button>
              )}
            </WriteGate>
          </div>
          <Fine>{SCOPE_NOTE[scope]}</Fine>
        </>
      ) : null}
      <TextField
        label="Name"
        value={name}
        placeholder={PLACEHOLDER}
        hint="Also the server’s name at DigitalOcean. Lowercase letters, digits and dashes."
        onChange={setName}
      />
      <Field label="Region" htmlFor={`${ids}-region`}>
        <select
          id={`${ids}-region`}
          className={SELECT_CLASS}
          value={regionSlug}
          disabled={regions.length === 0}
          onChange={(event) => {
            setRegion(event.target.value);
            setSize(null);
          }}
        >
          {regions.map((r) => (
            <option key={r.slug} value={r.slug}>
              {`${r.name} (${r.slug})`}
            </option>
          ))}
        </select>
      </Field>
      <div className="flex flex-col gap-1.5">
        <span className="text-md font-medium">Size</span>
        <div role="listbox" aria-label="Size" className="flex flex-col gap-1">
          {offered.map((s) => {
            const on = s.slug === sizeSlug;
            return (
              <button
                key={s.slug}
                type="button"
                role="option"
                aria-selected={on}
                onClick={() => {
                  setSize(s.slug);
                }}
                className={`flex w-full items-center gap-3 rounded-lg border px-2.5 py-1.5 text-left text-md hover:bg-hover ${on ? 'border-accent bg-accent-soft shadow-[0_0_0_1px_var(--accent)]' : 'border-line-2'}`}
              >
                <span className="flex min-w-0 flex-1 flex-col gap-px">
                  <Mono>{s.slug}</Mono>
                  <span className="text-xs whitespace-normal text-fg-2">
                    {`${String(s.vcpus)} vCPUs · ${String(Math.round(s.memory_mb / 1024))} GB memory · ${String(s.disk_gb)} GB disk`}
                    {s.recommended && choices.data !== undefined
                      ? ` · Holds this Wrapt’s ${formatBytes(choices.data.estimate_bytes)} with room to grow`
                      : ''}
                  </span>
                </span>
                <span className="flex flex-none flex-col items-end text-[12.5px] whitespace-nowrap">
                  <span>{`$${String(s.price_monthly)} a month`}</span>
                  <span className="text-fg-2">{`$${String(s.price_hourly)} an hour`}</span>
                </span>
                {s.recommended ? <Chip tone="rec">Recommended</Chip> : null}
                {on ? <Icon icon={Check} size={14} className="text-accent-ink" /> : null}
              </button>
            );
          })}
        </div>
        <Fine>Wrapt needs at least 4 GB of memory.</Fine>
      </div>
      <AddressSection value={address} onChange={setAddress} allowHome={false} />
      {shown === null ? null : <Note tone="warn">{shown}</Note>}
      <div className="flex flex-wrap items-center gap-2">
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || create.isPending || ctx.busy || !active}
              onClick={submit}
            >
              Create server
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}
