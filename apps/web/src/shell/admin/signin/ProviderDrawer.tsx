import { ApiError } from '@wrapt/api-client/query';
import { Button, Input, Pill, SegmentedControl, type SegmentedOption } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import type { ProviderView } from '@/shell/setup/panel-api';
import { writeErrorMessage } from '@/shell/states/write-error';
import { CheckRow, Dsec, Note } from '../plugins/marketplace-ui';
import { Field, SystemDrawer } from '../system/shared';
import {
  createProvider,
  isStale,
  setProviderSecret,
  testProvider,
  updateProvider,
  type CreateProviderBody,
  type ProviderTestBody,
  type ProviderTestResult as TestResult,
  type UpdateProviderBody,
} from './api';
import { refreshSignIn } from './queries';
import { ProviderTestResult } from './ProviderTestResult';
import { SecretField } from './SecretField';

type Preset = 'oidc' | 'google';

const PRESETS: readonly SegmentedOption<Preset>[] = [
  { value: 'oidc', label: 'Generic OIDC' },
  { value: 'google', label: 'Google preset' },
];

const DEFAULT_SCOPES = 'openid email profile';

/** What the form holds; the order stays text until it is checked. */
interface Draft {
  preset: Preset;
  name: string;
  issuer: string;
  client: string;
  scopes: string;
  trusted: boolean;
  order: string;
}

const RESERVED_SLUGS: readonly string[] = ['google', 'password'];

/** `Beta SSO` gives `beta-sso`; a reserved name gets `-oidc`. */
function slugOf(name: string): string {
  const slug = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40)
    .replace(/-+$/, '');
  if (slug === '') return 'provider';
  return RESERVED_SLUGS.includes(slug) ? `${slug}-oidc`.slice(0, 40) : slug;
}

/** `https`, or `http` on a loopback host; no credentials, query or fragment (ADR-0120 section 2). */
function issuerOk(issuer: string): boolean {
  try {
    const url = new URL(issuer.trim());
    const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
    const scheme = url.protocol === 'https:' || (url.protocol === 'http:' && loopback);
    return scheme && url.username === '' && url.search === '' && url.hash === '';
  } catch {
    return false;
  }
}

const scopesOf = (text: string): string[] => text.split(/\s+/).filter((s) => s !== '');

function initialDraft(provider: ProviderView | null, count: number): Draft {
  if (provider === null) {
    return {
      preset: 'oidc',
      name: '',
      issuer: '',
      client: '',
      scopes: DEFAULT_SCOPES,
      trusted: false,
      order: String(count + 1),
    };
  }
  return {
    preset: provider.preset === 'google' ? 'google' : 'oidc',
    name: provider.display_name,
    issuer: provider.issuer_url ?? '',
    client: provider.client_id ?? '',
    scopes: provider.scopes.join(' '),
    trusted: provider.trusted_for_email,
    order: String(provider.display_order),
  };
}

/** The first thing wrong with the form, as a sentence; nothing when it can be sent. */
function mistake(draft: Draft, creating: boolean): string | undefined {
  if (draft.name.trim() === '') return 'Give the provider a display name.';
  if (creating && !issuerOk(draft.issuer)) return 'The issuer URL must start with https://.';
  if (draft.client.trim() === '') return 'The client id is required.';
  if (creating && !scopesOf(draft.scopes).includes('openid'))
    return 'The scopes must include openid.';
  if (!/^\d+$/.test(draft.order.trim())) return 'The display order must be a whole number.';
  return undefined;
}

/** What changed, as the merge patch the server takes (the issuer never changes). */
function patchOf(provider: ProviderView, draft: Draft, locked: boolean): UpdateProviderBody {
  const order = Number(draft.order.trim());
  const patch: UpdateProviderBody = {};
  if (order !== provider.display_order) patch.display_order = order;
  if (locked) return patch;
  if (draft.name.trim() !== provider.display_name) patch.display_name = draft.name.trim();
  if (draft.client.trim() !== (provider.client_id ?? '')) patch.client_id = draft.client.trim();
  const scopes = scopesOf(draft.scopes);
  if (scopes.join(' ') !== provider.scopes.join(' ')) patch.scopes = scopes;
  if (draft.trusted !== provider.trusted_for_email) patch.trusted_for_email = draft.trusted;
  return patch;
}

interface SaveInput {
  target: ProviderView | null;
  create: CreateProviderBody;
  patch: UpdateProviderBody;
  secret: string;
}

interface Saved {
  row: ProviderView;
  /** The secret could not be set after the provider was saved. */
  failure: unknown;
}

function failureMessage(error: unknown, google: boolean): string {
  if (error instanceof ApiError && error.kind === 'conflict') {
    const reason = error.problem?.reason;
    if (reason === 'provider_exists')
      return google ? 'Google is already set up.' : 'A provider with that name already exists.';
    if (reason === 'managed_by_configuration')
      return 'This provider is managed by the server configuration.';
    if (reason === 'secret_store_unconfigured')
      return 'The server has no place to keep secrets yet. Set it up first.';
  }
  if (isStale(error)) return 'This provider changed elsewhere. Close the drawer and open it again.';
  return writeErrorMessage(error, 'save the provider');
}

/**
 * The provider drawer (mockup `drawerProvider`): add a generic OIDC provider or the Google preset,
 * or edit one. The secret is write-only (plan D6): it is sent once and never shown again. A new
 * provider is created disabled and the secret follows in a second call; if that call fails the
 * drawer keeps the provider and asks again for the secret. Credentials from the server
 * environment (`credential_source` `config`) are read-only, only the display order changes. The
 * issuer is fixed once saved. Test (OS6g-3) checks the provider's public documents and shows the
 * result under the form: a saved provider is tested by id, a draft by the issuer and slug in the
 * form; the secret is never sent. `testOnOpen` runs it at once (the Test button of a table row).
 */
export function ProviderDrawer({
  provider,
  count,
  notice,
  testOnOpen = false,
  onClose,
}: {
  /** The provider to edit; null to add one. */
  provider: ProviderView | null;
  /** How many providers there are (the new one sorts last). */
  count: number;
  /** A line shown at the top, such as why the drawer opened. */
  notice?: string;
  /** Run the provider test as the drawer opens. */
  testOnOpen?: boolean;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const stepUp = useStepUp();
  const write = useWriteState();
  // The test only reads public documents, so read-only maintenance does not stop it.
  const probeGate = useWriteState({ maintenanceExempt: true });
  const [current, setCurrent] = useState(provider);
  const [draft, setDraft] = useState(() => initialDraft(provider, count));
  const [secret, setSecret] = useState('');
  const [replacing, setReplacing] = useState(notice !== undefined);
  const [error, setError] = useState<string | undefined>(undefined);
  const [testResult, setTestResult] = useState<TestResult | undefined>(undefined);

  const creating = current === null;
  const locked = current?.credential_source === 'config';
  // Every test request gets a number; only the latest, still-open one may install its result.
  const testRun = useRef(0);
  const open = useRef(false);
  useEffect(() => {
    open.current = true;
    return () => {
      open.current = false;
    };
  }, []);
  const set = (patch: Partial<Draft>) => {
    // A result belongs to the issuer and slug it was run for: a draft whose issuer, name (the
    // slug's source) or preset changes drops it, and a response still on its way is ignored.
    if (creating && ('issuer' in patch || 'name' in patch || 'preset' in patch)) {
      testRun.current += 1;
      setTestResult(undefined);
    }
    setDraft((old) => ({ ...old, ...patch }));
  };

  const save = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn(async (input: SaveInput): Promise<Saved> => {
      let row = input.target ?? (await createProvider(api, input.create));
      if (input.target !== null && Object.keys(input.patch).length > 0)
        row = await updateProvider(api, input.target, input.patch);
      if (input.secret === '') return { row, failure: undefined };
      try {
        row = await setProviderSecret(api, row, input.secret);
      } catch (failure) {
        return { row, failure };
      }
      return { row, failure: undefined };
    }),
  });

  const probe = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((body: ProviderTestBody) => testProvider(api, body), {
      maintenanceExempt: true,
    }),
  });

  const runTest = () => {
    setError(undefined);
    let body: ProviderTestBody;
    if (current !== null) body = { provider_id: current.id };
    else {
      if (!issuerOk(draft.issuer)) {
        setError('The issuer URL must start with https://.');
        return;
      }
      body = {
        issuer_url: draft.issuer.trim(),
        slug: draft.preset === 'google' ? 'google' : slugOf(draft.name),
      };
    }
    testRun.current += 1;
    const run = testRun.current;
    setTestResult(undefined);
    probe.mutate(body, {
      onSuccess: (result) => {
        if (run !== testRun.current || !open.current) return;
        stepUp.dismiss();
        setTestResult(result);
      },
      onError: (failure) => {
        if (run !== testRun.current || !open.current) return;
        setTestResult(undefined);
        if (stepUp.handle(failure)) return;
        setError(writeErrorMessage(failure, 'test the provider'));
      },
    });
  };

  // The row's Test opens the drawer and runs the test once (not again if React remounts effects).
  const autoRan = useRef(false);
  useEffect(() => {
    if (!testOnOpen || autoRan.current) return;
    autoRan.current = true;
    runTest();
    // Once, on open: the closure of the first render is the one wanted.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const fail = (failure: unknown) => {
    if (stepUp.handle(failure)) return;
    setError(failureMessage(failure, creating && draft.preset === 'google'));
  };

  const choosePreset = (preset: Preset) => {
    set(
      preset === 'google'
        ? {
            preset,
            name: 'Google',
            issuer: 'https://accounts.google.com',
            scopes: DEFAULT_SCOPES,
            trusted: true,
          }
        : { preset, name: '', issuer: '', scopes: DEFAULT_SCOPES, trusted: false },
    );
  };

  const submit = () => {
    setError(undefined);
    const problem = mistake(draft, creating);
    if (problem !== undefined) {
      setError(problem);
      return;
    }
    const scopes = scopesOf(draft.scopes);
    save.mutate(
      {
        target: current,
        secret,
        patch: current === null ? {} : patchOf(current, draft, locked),
        create: {
          // The Google preset has the fixed slug `google`; the server enforces it.
          ...(draft.preset === 'google' ? { preset: 'google' as const } : {}),
          slug: draft.preset === 'google' ? 'google' : slugOf(draft.name),
          display_name: draft.name.trim(),
          issuer_url: draft.issuer.trim(),
          client_id: draft.client.trim(),
          scopes,
          trusted_for_email: draft.trusted,
          display_order: Number(draft.order.trim()),
        },
      },
      {
        onSuccess: (saved) => {
          refreshSignIn(api);
          if (saved.failure === undefined) {
            stepUp.dismiss();
            onClose();
            return;
          }
          // The provider exists now: stay on it and ask for the secret again.
          setCurrent(saved.row);
          setSecret('');
          setReplacing(true);
          fail(saved.failure);
        },
        onError: (failure) => {
          if (isStale(failure)) {
            refreshSignIn(api);
          }
          fail(failure);
        },
      },
    );
  };

  const lead = creating
    ? 'Created disabled. Turn it on when you have checked it.'
    : locked
      ? 'Set up in the server environment'
      : 'Generic OpenID Connect';

  return (
    <SystemDrawer
      title={current === null ? 'Add a sign-in provider' : current.display_name}
      onClose={onClose}
    >
      <div className="flex items-center gap-2">
        {current === null ? (
          <span className="font-mono text-sm text-fg-3">New provider</span>
        ) : (
          <>
            <span className="font-mono text-sm text-fg-3">{current.slug}</span>
            <Pill variant={current.enabled ? 'run' : 'idle'}>
              {current.enabled ? 'Enabled' : 'Disabled'}
            </Pill>
          </>
        )}
      </div>
      <p className="text-md text-fg-3">{lead}</p>
      {creating && (
        <Dsec title="Type">
          <SegmentedControl
            label="Type"
            options={PRESETS}
            value={draft.preset}
            onValueChange={choosePreset}
            className="self-start"
          />
        </Dsec>
      )}
      {notice !== undefined && <Note tone="warn">{notice}</Note>}
      {error !== undefined && (
        <Note tone="warn" alert>
          {error}
        </Note>
      )}
      {stepUp.prompt}
      <div className="flex flex-col gap-3.5">
        <Field label="Display name">
          {(id) => (
            <Input
              id={id}
              autoComplete="off"
              disabled={locked}
              value={draft.name}
              onChange={(event) => {
                set({ name: event.target.value });
              }}
            />
          )}
        </Field>
        <Field label="Issuer URL">
          {(id) => (
            <Input
              id={id}
              className="font-mono"
              autoComplete="off"
              spellCheck={false}
              placeholder="https://id.example"
              disabled={!creating}
              value={draft.issuer}
              onChange={(event) => {
                set({ issuer: event.target.value });
              }}
            />
          )}
        </Field>
        <Field label="Client id">
          {(id) => (
            <Input
              id={id}
              className="font-mono"
              autoComplete="off"
              spellCheck={false}
              disabled={locked}
              value={draft.client}
              onChange={(event) => {
                set({ client: event.target.value });
              }}
            />
          )}
        </Field>
        <Field label="Client secret">
          {(id) => (
            <SecretField
              id={id}
              hasSecret={current?.has_secret ?? false}
              fromEnvironment={locked}
              replacing={replacing}
              value={secret}
              onChange={setSecret}
              onReplace={() => {
                setReplacing(true);
              }}
            />
          )}
        </Field>
        <Field label="Scopes">
          {(id) => (
            <Input
              id={id}
              className="font-mono"
              autoComplete="off"
              spellCheck={false}
              disabled={locked}
              value={draft.scopes}
              onChange={(event) => {
                set({ scopes: event.target.value });
              }}
            />
          )}
        </Field>
        <CheckRow
          checked={draft.trusted}
          disabled={locked}
          onChange={(trusted) => {
            set({ trusted });
          }}
        >
          Trusted for email: treat the provider&apos;s email as verified
        </CheckRow>
        <Field label="Display order">
          {(id) => (
            <Input
              id={id}
              className="max-w-[100px]"
              inputMode="numeric"
              autoComplete="off"
              value={draft.order}
              onChange={(event) => {
                set({ order: event.target.value });
              }}
            />
          )}
        </Field>
      </div>
      {testResult && <ProviderTestResult result={testResult} />}
      <div className="flex flex-wrap gap-2">
        <Button onClick={onClose}>Cancel</Button>
        {(current === null || current.kind === 'oidc') && (
          <Button disabled={probe.isPending || probeGate.disabled} onClick={runTest}>
            {probe.isPending ? 'Testing…' : 'Test'}
          </Button>
        )}
        <Button variant="primary" disabled={save.isPending || write.disabled} onClick={submit}>
          {creating ? 'Add provider' : 'Save changes'}
        </Button>
      </div>
    </SystemDrawer>
  );
}
