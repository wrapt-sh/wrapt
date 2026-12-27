import type { AnalyticsProperty, ConsentMode, NewWriteKey } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  SegmentedControl,
} from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { useId, useState } from 'react';
import { Choice, TD, TH } from '../components/parts';
import { firstError, rowError } from '../errors';
import { MODE_LABEL, trackerSnippet } from '../format';
import {
  createWriteKey,
  revokeWriteKey,
  rotateBrowserKey,
  setConsentPolicy,
  updateProperty,
} from './api';
import {
  HostsEditor,
  NetworksEditor,
  ZoneList,
  hostRows,
  hostsBody,
  netRows,
  type HostRow,
  type NetRow,
} from './editors';
import {
  AdminPanel,
  ConfirmDialog,
  CopyButton,
  Problems,
  SecretBox,
  SetRow,
  StaleNotice,
  useWrite,
} from './parts';

const day = (iso: string): string =>
  new Date(iso).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });

// ---- General ---------------------------------------------------------------------------------

interface FormProps {
  property: AnalyticsProperty;
  /** A save came back `412`. */
  onStale: () => void;
}

function GeneralForm({ property, onStale }: FormProps) {
  const id = useId();
  // The version the form shows is its `If-Match`; a newer one means someone else changed it (412).
  const [version] = useState(property.version);
  const [name, setName] = useState(property.name);
  const [timezone, setTimezone] = useState(property.timezone);
  const [cookie, setCookie] = useState(property.cookie_domain ?? '');
  const save = useWrite(
    () =>
      updateProperty(property.slug, version, {
        name: name.trim(),
        timezone: timezone.trim(),
        cookie_domain: cookie.trim() === '' ? null : cookie.trim(),
      }),
    undefined,
    onStale,
  );
  const fields = save.problem?.fields ?? new Map<string, string>();
  const err = (p: string) => firstError(fields, p);
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        save.run(undefined);
      }}
    >
      <SetRow label="Name" htmlFor={`${id}-name`}>
        <Input
          id={`${id}-name`}
          className="w-72 max-w-full"
          value={name}
          aria-invalid={fields.has('/name') || undefined}
          onChange={(e) => {
            setName(e.target.value);
          }}
        />
        {err('/name') ? <p className="text-xs text-bad-ink">{err('/name')}</p> : null}
      </SetRow>
      <SetRow
        label="Time zone"
        hint="Defines the day. A change applies to days that have not started."
        htmlFor={`${id}-tz`}
      >
        <Input
          id={`${id}-tz`}
          className="w-72 max-w-full"
          list={`${id}-zones`}
          value={timezone}
          aria-invalid={fields.has('/timezone') || undefined}
          onChange={(e) => {
            setTimezone(e.target.value);
          }}
        />
        <ZoneList id={`${id}-zones`} />
        {err('/timezone') ? <p className="text-xs text-bad-ink">{err('/timezone')}</p> : null}
      </SetRow>
      <SetRow label="Cookie domain" htmlFor={`${id}-cookie`}>
        <Input
          id={`${id}-cookie`}
          className="w-72 max-w-full font-mono"
          placeholder="acme.example"
          value={cookie}
          aria-invalid={fields.has('/cookie_domain') || undefined}
          onChange={(e) => {
            setCookie(e.target.value);
          }}
        />
        {err('/cookie_domain') ? (
          <p className="text-xs text-bad-ink">{err('/cookie_domain')}</p>
        ) : null}
      </SetRow>
      <div className="flex flex-col items-start gap-2 pt-2">
        <Problems problem={save.problem} />
        <Button type="submit" variant="primary" size="sm" disabled={save.busy}>
          Save general
        </Button>
      </div>
    </form>
  );
}

// ---- Hosts and internal networks -------------------------------------------------------------

function HostsForm({ property, onStale }: FormProps) {
  const [version] = useState(property.version);
  const [rows, setRows] = useState<HostRow[]>(() => hostRows(property.hosts));
  const save = useWrite(
    () => updateProperty(property.slug, version, { hosts: hostsBody(rows) }),
    undefined,
    onStale,
  );
  return (
    <form
      className="flex flex-col items-start gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        save.run(undefined);
      }}
    >
      <div className="w-full">
        <HostsEditor rows={rows} onChange={setRows} errors={save.problem?.fields ?? new Map()} />
      </div>
      <Problems problem={save.problem} />
      <Button type="submit" variant="primary" size="sm" disabled={save.busy}>
        Save hosts
      </Button>
    </form>
  );
}

function NetworksForm({ property, onStale }: FormProps) {
  const [version] = useState(property.version);
  const [rows, setRows] = useState<NetRow[]>(() => netRows(property.internal_networks));
  const save = useWrite(
    () =>
      updateProperty(property.slug, version, {
        internal_networks: rows.map((r) => r.cidr.trim()).filter((c) => c !== ''),
      }),
    undefined,
    onStale,
  );
  return (
    <form
      className="flex flex-col items-start gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        save.run(undefined);
      }}
    >
      <div className="w-full">
        <NetworksEditor rows={rows} onChange={setRows} errors={save.problem?.fields ?? new Map()} />
      </div>
      <Problems problem={save.problem} />
      <Button type="submit" variant="primary" size="sm" disabled={save.busy}>
        Save networks
      </Button>
    </form>
  );
}

// ---- Keys ------------------------------------------------------------------------------------

function CreateKeyDialog({ slug, onClose }: { slug: string; onClose: () => void }) {
  const id = useId();
  const [label, setLabel] = useState('');
  const [made, setMade] = useState<NewWriteKey>();
  const [local, setLocal] = useState<string>();
  const save = useWrite((l: string) => createWriteKey(slug, l), setMade);
  const error = firstError(save.problem?.fields ?? new Map(), '/label') ?? local;
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        {made ? (
          <>
            <DialogHeader>
              <DialogTitle className="text-[16px]">Write key {made.label}</DialogTitle>
              <DialogDescription className="text-sm text-fg-3">
                Use it from your servers to send events.
              </DialogDescription>
            </DialogHeader>
            <DialogBody>
              <SecretBox secret={made.secret} label={made.label} />
            </DialogBody>
            <DialogFooter>
              <Button type="button" variant="primary" onClick={onClose}>
                Done
              </Button>
            </DialogFooter>
          </>
        ) : (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              if (label.trim() === '') {
                setLocal('Add a label.');
                return;
              }
              setLocal(undefined);
              save.run(label.trim());
            }}
          >
            <DialogHeader>
              <DialogTitle className="text-[16px]">Create write key</DialogTitle>
              <DialogDescription className="text-sm text-fg-3">
                A server key sends events without a browser.
              </DialogDescription>
            </DialogHeader>
            <DialogBody>
              <label htmlFor={`${id}-label`} className="text-sm font-medium text-fg-2">
                Label
              </label>
              <Input
                id={`${id}-label`}
                value={label}
                placeholder="billing-service"
                aria-invalid={error !== undefined || undefined}
                onChange={(e) => {
                  setLabel(e.target.value);
                }}
              />
              {error ? <p className="text-xs text-bad-ink">{error}</p> : null}
              <Problems problem={save.problem} />
            </DialogBody>
            <DialogFooter>
              <Button type="button" onClick={onClose}>
                Cancel
              </Button>
              <Button type="submit" variant="primary" disabled={save.busy}>
                Create key
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}

function KeysPanel({ property }: { property: AnalyticsProperty }) {
  const [rotating, setRotating] = useState(false);
  const [creating, setCreating] = useState(false);
  const [revoking, setRevoking] = useState<{ id: string; label: string }>();
  const rotate = useWrite(
    () => rotateBrowserKey(property.slug),
    () => {
      setRotating(false);
    },
  );
  const revoke = useWrite(
    (keyId: string) => revokeWriteKey(property.slug, keyId),
    () => {
      setRevoking(undefined);
    },
  );
  const keys = [...property.browser_keys].sort((a, b) => b.created_at.localeCompare(a.created_at));
  const current = keys.find((k) => k.expires_at == null);
  const previous = keys.filter((k) => k.expires_at != null);
  const hasBrowser = property.kind !== 'server';
  return (
    <AdminPanel
      title="Keys"
      actions={
        <Button
          size="sm"
          onClick={() => {
            setCreating(true);
          }}
        >
          <Icon icon={Plus} size={14} />
          Create write key
        </Button>
      }
    >
      {hasBrowser ? (
        <div className="mb-3">
          <SetRow label="Browser key">
            <span className="flex flex-wrap items-center gap-2">
              <code className="font-mono text-[12px]">{current?.key ?? '–'}</code>
              <Button
                size="sm"
                onClick={() => {
                  rotate.clear();
                  setRotating(true);
                }}
              >
                Rotate
              </Button>
            </span>
          </SetRow>
          {previous.map((k) => (
            <SetRow key={k.key} label="Previous browser key">
              <span className="flex flex-wrap items-center gap-2 text-fg-2">
                <code className="font-mono text-[12px]">{k.key}</code>
                <span className="text-sm text-fg-3">
                  valid until {k.expires_at ? day(k.expires_at) : ''}
                </span>
              </span>
            </SetRow>
          ))}
        </div>
      ) : null}
      <div className="overflow-x-auto">
        <table className="w-full border-collapse text-md">
          <caption className="sr-only">Write keys</caption>
          <thead>
            <tr>
              <th className={TH}>Label</th>
              <th className={TH}>Created</th>
              <th className={TH}>Revoked</th>
              <th className={TH}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {property.write_keys.map((k) => (
              <tr key={k.id} className="group/row">
                <td className={TD}>{k.label}</td>
                <td className={TD}>{day(k.created_at)}</td>
                <td className={TD}>{k.revoked_at ? day(k.revoked_at) : '–'}</td>
                <td className={`${TD} text-right`}>
                  {k.revoked_at ? null : (
                    <Button
                      size="sm"
                      variant="ghost"
                      aria-label={`Revoke ${k.label}`}
                      onClick={() => {
                        revoke.clear();
                        setRevoking({ id: k.id, label: k.label });
                      }}
                    >
                      Revoke
                    </Button>
                  )}
                </td>
              </tr>
            ))}
            {property.write_keys.length === 0 ? (
              <tr>
                <td colSpan={4} className="px-2.5 py-3 text-fg-3">
                  No write keys.
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      <ConfirmDialog
        open={rotating}
        title="Rotate the browser key?"
        description="The tracker snippet needs the new key. The current key keeps working for a while."
        confirm="Rotate key"
        busy={rotate.busy}
        problem={rotate.problem}
        onConfirm={() => {
          rotate.run(undefined);
        }}
        onClose={() => {
          setRotating(false);
        }}
      />
      <ConfirmDialog
        open={revoking !== undefined}
        title={`Revoke ${revoking?.label ?? 'the key'}?`}
        description="Servers using this key stop being accepted. This cannot be undone."
        confirm="Revoke key"
        busy={revoke.busy}
        problem={revoke.problem}
        onConfirm={() => {
          if (revoking) revoke.run(revoking.id);
        }}
        onClose={() => {
          setRevoking(undefined);
        }}
      />
      {creating ? (
        <CreateKeyDialog
          slug={property.slug}
          onClose={() => {
            setCreating(false);
          }}
        />
      ) : null}
    </AdminPanel>
  );
}

function SnippetPanel({ property }: { property: AnalyticsProperty }) {
  const key = property.browser_keys.find((k) => k.expires_at == null)?.key ?? '';
  const snippet = trackerSnippet(
    key === '' ? 'BROWSER_KEY' : key,
    property.kind === 'app' ? 'app' : 'web',
  );
  return (
    <AdminPanel
      title="Tracker snippet"
      actions={key === '' ? null : <CopyButton text={snippet} label="Copy tracker snippet" />}
    >
      <pre
        aria-label="Tracker snippet code"
        className="overflow-x-auto rounded-sm bg-sunken px-3 py-2.5 font-mono text-[12px] leading-relaxed whitespace-pre-wrap break-all"
      >
        <code>{snippet}</code>
      </pre>
    </AdminPanel>
  );
}

// ---- Consent and regions ---------------------------------------------------------------------

const MODES: { value: ConsentMode; label: string }[] = [
  { value: 'consent_required', label: MODE_LABEL.consent_required },
  { value: 'exempt_measurement', label: MODE_LABEL.exempt_measurement },
  { value: 'full', label: MODE_LABEL.full },
];

/** A country (`DE`), a subdivision (`US-CA`) or the groups `EEA`, `UK` and `CH`. */
export const REGION = /^(?:[A-Z]{2}|[A-Z]{2}-[A-Z0-9]{1,3}|EEA)$/;

interface RegionRow {
  region: string;
  mode: ConsentMode;
}

function ConsentForm({ property, onStale }: FormProps) {
  const id = useId();
  const policy = property.consent_policy;
  const [defaultMode, setDefaultMode] = useState<ConsentMode>(policy.default_mode);
  const [rows, setRows] = useState<RegionRow[]>(() =>
    Object.entries(policy.modes).map(([region, mode]) => ({ region, mode })),
  );
  const [region, setRegion] = useState('');
  const [mode, setMode] = useState<ConsentMode>('consent_required');
  const [local, setLocal] = useState<string>();
  const save = useWrite(
    () =>
      setConsentPolicy(property.slug, {
        default_mode: defaultMode,
        modes: Object.fromEntries(rows.map((r) => [r.region, r.mode])),
      }),
    undefined,
    onStale,
  );
  const fields = save.problem?.fields ?? new Map<string, string>();

  const add = (): void => {
    const code = region.trim().toUpperCase();
    if (!REGION.test(code)) {
      setLocal('Use a country code such as DE, a region such as US-CA, or EEA.');
      return;
    }
    if (rows.some((r) => r.region === code)) {
      setLocal(`${code} is already listed.`);
      return;
    }
    setLocal(undefined);
    setRows([...rows, { region: code, mode }]);
    setRegion('');
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        save.run(undefined);
      }}
    >
      <SetRow label="Default mode" hint="For visitors from a region that is not listed.">
        <SegmentedControl
          label="Default mode"
          options={MODES}
          value={defaultMode}
          onValueChange={setDefaultMode}
        />
      </SetRow>
      <div className="overflow-x-auto pt-1">
        <table className="w-full border-collapse text-md">
          <caption className="sr-only">Regions</caption>
          <thead>
            <tr>
              <th className={TH}>Region</th>
              <th className={TH}>Mode</th>
              <th className={TH}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const error = rowError(fields, `/modes/${row.region}`);
              return (
                <tr key={row.region} className="group/row">
                  <td className={`${TD} font-mono`}>{row.region}</td>
                  <td className={TD}>
                    <Choice
                      label={`Mode for ${row.region}`}
                      value={row.mode}
                      options={MODES}
                      invalid={error !== undefined}
                      className="w-52"
                      onChange={(next) => {
                        setRows(
                          rows.map((r) => (r.region === row.region ? { ...r, mode: next } : r)),
                        );
                      }}
                    />
                    {error ? <p className="mt-1 text-xs text-bad-ink">{error}</p> : null}
                  </td>
                  <td className={`${TD} text-right`}>
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon-sm"
                      aria-label={`Remove ${row.region}`}
                      onClick={() => {
                        setRows(rows.filter((r) => r.region !== row.region));
                      }}
                    >
                      <Icon icon={X} size={14} />
                    </Button>
                  </td>
                </tr>
              );
            })}
            {rows.length === 0 ? (
              <tr>
                <td colSpan={3} className="px-2.5 py-3 text-fg-3">
                  No regions listed.
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      <div className="flex flex-wrap items-start gap-2 pt-2">
        <div className="flex flex-col gap-1">
          <Input
            id={`${id}-region`}
            aria-label="Region code"
            aria-invalid={local !== undefined || undefined}
            className="w-36 font-mono"
            placeholder="DE, US-CA, EEA"
            value={region}
            onChange={(e) => {
              setRegion(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                add();
              }
            }}
          />
        </div>
        <Choice
          label="Mode for the new region"
          value={mode}
          options={MODES}
          className="w-52"
          onChange={setMode}
        />
        <Button type="button" size="sm" onClick={add}>
          <Icon icon={Plus} size={14} />
          Add region
        </Button>
      </div>
      {local ? (
        <p role="alert" className="pt-1 text-xs text-bad-ink">
          {local}
        </p>
      ) : null}
      <div className="flex flex-col items-start gap-2 pt-3">
        <Problems problem={save.problem} />
        {[...fields]
          .filter(([p]) => !p.startsWith('/modes/'))
          .map(([p, text]) => (
            <p key={p} role="alert" className="text-sm text-bad-ink">
              {text}
            </p>
          ))}
        <Button type="submit" variant="primary" size="sm" disabled={save.busy}>
          Save consent policy
        </Button>
      </div>
    </form>
  );
}

// ---- The settings of one property ------------------------------------------------------------

/**
 * Every form is keyed by the property's version, so after a write (or a change by someone else) it
 * shows the latest data and its `If-Match` is the version it showed. A `412` leaves the notice up
 * until Reload.
 */
export function PropertySettings({ property }: { property: AnalyticsProperty }) {
  const [stale, setStale] = useState(false);
  const key = `${property.slug}:${String(property.version)}`;
  const onStale = (): void => {
    setStale(true);
  };
  return (
    <>
      {stale ? (
        <StaleNotice
          onReload={() => {
            setStale(false);
          }}
        />
      ) : null}
      <AdminPanel title="General" note={property.name}>
        <GeneralForm key={key} property={property} onStale={onStale} />
      </AdminPanel>
      <AdminPanel title="Hosts">
        <HostsForm key={key} property={property} onStale={onStale} />
      </AdminPanel>
      <AdminPanel title="Internal networks">
        <NetworksForm key={key} property={property} onStale={onStale} />
      </AdminPanel>
      <KeysPanel property={property} />
      {property.kind === 'server' ? null : <SnippetPanel property={property} />}
      <AdminPanel
        title="Consent and regions"
        note={`Version ${String(property.consent_policy.version)}`}
      >
        <ConsentForm
          key={`${property.slug}:${String(property.consent_policy.version)}`}
          property={property}
          onStale={onStale}
        />
      </AdminPanel>
    </>
  );
}
