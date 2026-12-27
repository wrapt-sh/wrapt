import type { AllowedFor, RunnerProfile, RunnerState } from '@wrapt/api-client/platform';
import { clockTime } from '../format';
import { skillDay } from './skill-md';

/** The kind in words; `unannounced` is the implicit `default` before a control plane announced it. */
export function kindLabel(kind: string): string {
  if (kind === 'k8s') return 'Kubernetes';
  if (kind === 'docker') return 'Docker';
  return 'Not announced yet';
}

const EGRESS: Record<string, string> = {
  open: 'Open',
  'host-guard': 'Host guard',
  'provider-allowlist': 'Provider allowlist',
  proxy: 'Proxy',
};

/** The egress badge in words (mockup `RN_EGRESS`). */
export const egressLabel = (badge: string): string => EGRESS[badge] ?? badge;

/** Who may name the runner when starting a thread (mockup column `allowed`). */
export function allowedText(allowed: AllowedFor): string {
  if (allowed.mode === 'everyone') return 'Everyone';
  if (allowed.mode === 'admins') return 'Administrators only';
  const n = allowed.users?.length ?? 0;
  return `${String(n)} ${n === 1 ? 'person' : 'people'}`;
}

/** "14:05", or `null` when the control plane never connected. */
export const lastSeenClock = (runner: Pick<RunnerProfile, 'last_seen'>): string | null =>
  runner.last_seen ? clockTime(runner.last_seen) : null;

/** Whether threads of different people share the backend. */
export const isShared = (runner: RunnerProfile): boolean => runner.cross_thread === 'shared';

/** A shared runner nobody has acknowledged yet: enabling it needs the acknowledgement. */
export const needsAcknowledgement = (runner: RunnerProfile): boolean =>
  isShared(runner) && !runner.acknowledged;

/** `1 project` and `3 projects`. */
export const projectCount = (n: number): string =>
  `${String(n)} ${n === 1 ? 'project' : 'projects'}`;

/** The capability rows of the drawer, in the mockup's order; `null` is "not announced". */
export function capabilityRows(runner: RunnerProfile): [label: string, value: string | null][] {
  const c = runner.capabilities;
  return [
    ['Isolation', c.isolation ?? null],
    ['Persistence', c.persistence ?? null],
    [
      'Snapshots',
      c.snapshots == null
        ? null
        : c.snapshots
          ? `Yes${c.snapshot_kind ? ` (${c.snapshot_kind})` : ''}`
          : 'No',
    ],
    ['Docker in thread', c.docker_in_thread ?? null],
    ['Console', c.console ?? null],
    ['Egress', egressLabel(runner.egress_badge)],
    ['Reachability', c.reachability ?? null],
    ['Guest transport', c.guest_transport ?? null],
    ['Secrets', c.secrets ?? null],
    ['Image', c.image ?? null],
    [
      'Longest session',
      c.max_session_hours == null ? null : `${String(c.max_session_hours)} hours`,
    ],
  ];
}

/** The settings of a profile as text pairs: values of `config` and `secret_refs` are strings. */
export function entriesOf(value: unknown): [string, string][] {
  if (typeof value !== 'object' || value === null) return [];
  return Object.entries(value as Record<string, unknown>).map(([k, v]) => [
    k,
    typeof v === 'string' ? v : JSON.stringify(v),
  ]);
}

/** The setting a secret reference fills: `docker` takes `host`, `k8s` takes `kubeconfig`. */
export const referenceSetting = (kind: string): string => (kind === 'k8s' ? 'kubeconfig' : 'host');

/** `key=value` lines of a profile's configuration (the edit form's Settings field). */
export const settingsText = (config: unknown): string =>
  entriesOf(config)
    .map(([key, value]) => `${key}=${value}`)
    .join('\n');

/** The settings the server types as positive whole numbers. */
const COUNT_KEYS = ['max_running', 'thread_memory_cap_mib', 'thread_cpu_cap'];

/** A setting value as the server types it: a count is a number, the rest is text. */
export type SettingValue = string | number;

/** The lines of the Settings field as pairs, or the first line that is not `key=value`. */
export function parseSettings(
  text: string,
): { settings: Record<string, SettingValue> } | { bad: string } {
  const settings: Record<string, SettingValue> = {};
  for (const raw of text.split('\n')) {
    const line = raw.trim();
    if (line === '') continue;
    const at = line.indexOf('=');
    if (at < 1) return { bad: line };
    const key = line.slice(0, at).trim();
    const value = line.slice(at + 1).trim();
    settings[key] = COUNT_KEYS.includes(key) && /^[0-9]+$/.test(value) ? Number(value) : value;
  }
  return { settings };
}

const SECRET_NAME = /^[a-z0-9][a-z0-9_-]{0,63}$/;

/** Whether `name` is a stored secret name (`store:NAME`): the server's rule. */
export const isSecretName = (name: string): boolean => SECRET_NAME.test(name);

/** The NAME of a `store:NAME` reference, or null for `env:` and `file:` references. */
export const storeName = (reference: string): string | null =>
  reference.startsWith('store:') ? reference.slice('store:'.length) : null;

/**
 * Whether `reference` is a reference name the server accepts: `env:NAME` (letters, digits and `_`,
 * not starting with a digit), `file:PATH` (a relative path of safe characters, no `.` or `..`) or
 * `store:NAME` (a lowercase name of letters, digits, `_` and `-`, up to 64).
 */
export function validReference(reference: string): boolean {
  const at = reference.indexOf(':');
  const scheme = reference.slice(0, at);
  const name = reference.slice(at + 1);
  if (at < 0 || name === '') return false;
  if (scheme === 'store') return isSecretName(name);
  if (scheme === 'env') return name.length <= 128 && /^[A-Za-z_][A-Za-z0-9_]*$/.test(name);
  if (scheme === 'file')
    return (
      name.length <= 200 &&
      !name.startsWith('/') &&
      /^[A-Za-z0-9_.\-/]+$/.test(name) &&
      name.split('/').every((part) => part !== '' && part !== '.' && part !== '..')
    );
  return false;
}

/** What a new runner of `kind` cannot start without (the server's `require` rule), or null. */
export function missingForKind(
  kind: string,
  settings: Record<string, SettingValue>,
  reference: string,
): string | null {
  if (kind === 'k8s')
    return 'image_stable' in settings ? null : 'A Kubernetes runner needs image_stable.';
  return 'host' in settings || 'socket' in settings || reference !== ''
    ? null
    : 'A Docker runner needs a host or socket setting, or a host reference.';
}

/** The `who may name it` choices of the edit form. */
export const ALLOWED_MODES = [
  ['everyone', 'Everyone'],
  ['admins', 'Administrators only'],
  ['listed', 'Listed people'],
] as const;

/**
 * The merge patch for an edit: only what changed. A setting that left the text becomes `null`
 * (removed); `allowed_for` is sent when the mode changed (a listed runner keeps its people).
 */
export function editPatch(
  runner: RunnerProfile,
  next: { settings: Record<string, SettingValue>; reference: string; mode: AllowedFor['mode'] },
): {
  config?: Record<string, SettingValue | null>;
  secret_refs?: Record<string, string | null>;
  allowed_for?: AllowedFor;
} {
  const patch: ReturnType<typeof editPatch> = {};
  const before = Object.fromEntries(entriesOf(runner.config));
  const config: Record<string, SettingValue | null> = {};
  for (const [key, value] of Object.entries(next.settings))
    if (before[key] !== String(value)) config[key] = value;
  for (const key of Object.keys(before)) if (!(key in next.settings)) config[key] = null;
  if (Object.keys(config).length > 0) patch.config = config;
  const setting = referenceSetting(runner.kind);
  const had = Object.fromEntries(entriesOf(runner.secret_refs))[setting] ?? '';
  if (next.reference !== had)
    patch.secret_refs = { [setting]: next.reference === '' ? null : next.reference };
  if (next.mode !== runner.allowed_for.mode)
    patch.allowed_for = {
      mode: next.mode,
      users: next.mode === 'listed' ? [...(runner.allowed_for.users ?? [])] : [],
    };
  return patch;
}

/**
 * The one state of a profile (OV4e, plan D1): what the server sent, else the same precedence from
 * the older fields (retired, disabled, draining, the lease, then full against the cap).
 */
export function profileState(runner: RunnerProfile): RunnerState {
  if (runner.state) return runner.state;
  if (runner.retired_at) return 'retired';
  if (!runner.enabled) return 'disabled';
  if (runner.draining_since) return 'draining';
  if (runner.health === 'never_seen') return 'never_seen';
  if (runner.health === 'offline') return 'offline';
  return typeof runner.max_running === 'number' && runner.running >= runner.max_running
    ? 'full'
    : 'online';
}

/** `1 thread is running` and `2 threads are running`. */
export const threadsRunning = (n: number): string =>
  `${String(n)} ${n === 1 ? 'thread is' : 'threads are'} running`;

/**
 * The small line under the state pill in the list (mockup `rnStateSub`): when an offline runner was
 * last seen, since when a draining one drains and how many threads run on it, or the day an
 * unpaired one was unpaired. `null` for the other states.
 */
export function stateSub(runner: RunnerProfile): string | null {
  switch (profileState(runner)) {
    case 'offline': {
      const seen = lastSeenClock(runner);
      return seen ? `Last seen ${seen}` : null;
    }
    case 'draining': {
      const since = runner.draining_since ? `Since ${clockTime(runner.draining_since)} · ` : '';
      return `${since}${String(runner.running)} running`;
    }
    case 'retired':
      return runner.retired_at ? `On ${skillDay(runner.retired_at)}` : null;
    default:
      return null;
  }
}

/**
 * The drawer's note for a draining runner (plan D5): the bold lead ("Draining since 14:02 · 2
 * running.") and the rest; at zero running, "Nothing runs on it now. You can unpair or disable it."
 */
export function drainNote(runner: RunnerProfile): { lead: string; rest: string } {
  const since = runner.draining_since ? ` since ${clockTime(runner.draining_since)}` : '';
  if (runner.running > 0)
    return {
      lead: `Draining${since} · ${String(runner.running)} running.`,
      rest: 'New threads cannot choose it; running threads finish and suspended ones resume here.',
    };
  return {
    lead: `Draining${since}.`,
    rest: 'Nothing runs on it now. You can unpair or disable it.',
  };
}

/**
 * What still points at a runner, for the unpair dialog (mockup `MODALS.runnerunpair`): the instance
 * default and the project defaults. The admin API has no count of suspended threads, so that is
 * not listed here; the dialog says in general words what happens to them.
 */
export function pointersTo(runner: RunnerProfile): string[] {
  const n = runner.project_override_count;
  return [
    ...(runner.is_default ? ['It is the instance default.'] : []),
    ...(n > 0 ? [`${String(n)} project default${n > 1 ? 's name' : ' names'} it.`] : []),
  ];
}
