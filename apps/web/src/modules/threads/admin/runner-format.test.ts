import type { RunnerProfile } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import {
  drainNote,
  editPatch,
  isSecretName,
  parseSettings,
  pointersTo,
  profileState,
  settingsText,
  stateSub,
  storeName,
  threadsRunning,
  validReference,
} from './runner-format';
import { clockTime } from '../format';

const runner = {
  name: 'k8s-prod',
  kind: 'k8s',
  config: { context: 'prod', namespace: 'wrapt-threads' },
  secret_refs: { kubeconfig: 'file:k8s-prod.kubeconfig' },
  allowed_for: { mode: 'everyone', users: [] },
} as unknown as RunnerProfile;

describe('settings text', () => {
  it('round-trips key=value lines and names the first bad line', () => {
    expect(settingsText(runner.config)).toBe('context=prod\nnamespace=wrapt-threads');
    expect(parseSettings('context=prod\n\n namespace = x=y ')).toEqual({
      settings: { context: 'prod', namespace: 'x=y' },
    });
    expect(parseSettings('context=prod\noops')).toEqual({ bad: 'oops' });
  });
});

describe('editPatch', () => {
  const same = {
    settings: { context: 'prod', namespace: 'wrapt-threads' },
    reference: 'file:k8s-prod.kubeconfig',
    mode: 'everyone' as const,
  };
  it('is empty when nothing changed', () => {
    expect(editPatch(runner, same)).toEqual({});
  });
  it('sets, removes and re-points only what changed', () => {
    expect(
      editPatch(runner, {
        settings: { context: 'prod', zone: 'eu' },
        reference: '',
        mode: 'admins',
      }),
    ).toEqual({
      config: { zone: 'eu', namespace: null },
      secret_refs: { kubeconfig: null },
      allowed_for: { mode: 'admins', users: [] },
    });
  });
});

describe('numeric settings', () => {
  it('sends the counts as numbers and leaves text as text', () => {
    expect(parseSettings('max_running=8\nzone=eu\nthread_cpu_cap=2')).toEqual({
      settings: { max_running: 8, zone: 'eu', thread_cpu_cap: 2 },
    });
  });
  it('does not see a change in a count that was not edited', () => {
    const counted = { ...runner, config: { max_running: 8 } } as unknown as RunnerProfile;
    expect(
      editPatch(counted, {
        settings: { max_running: 8 },
        reference: 'file:k8s-prod.kubeconfig',
        mode: 'everyone',
      }),
    ).toEqual({});
  });
});

describe('validReference', () => {
  it('follows the server: env names and relative file paths', () => {
    for (const ok of ['env:LAB_HOST', 'file:k8s.kubeconfig', 'file:clusters/prod.kubeconfig'])
      expect(validReference(ok), ok).toBe(true);
    for (const bad of ['sk-live-1', 'env:1A', 'env:', 'file:/abs', 'file:../x', 'file:a//b'])
      expect(validReference(bad), bad).toBe(false);
  });
});

describe('validReference: store names (OS4b-5)', () => {
  it('accepts store:NAME with the server rule', () => {
    for (const ok of [
      'store:staging-kubeconfig',
      'store:0-a',
      'store:a',
      `store:${'a'.repeat(64)}`,
    ])
      expect(validReference(ok), ok).toBe(true);
  });

  it('refuses a bad stored name', () => {
    for (const bad of [
      'store:Bad Name',
      'store:',
      'store:_a',
      'store:-a',
      'store:A',
      'store:a.b',
      `store:${'a'.repeat(65)}`,
    ])
      expect(validReference(bad), bad).toBe(false);
  });
});

describe('storeName and isStoreName', () => {
  it('reads the name of a store: reference and nothing else', () => {
    expect(storeName('store:staging-kubeconfig')).toBe('staging-kubeconfig');
    expect(storeName('env:HOST')).toBeNull();
    expect(storeName('file:a.kubeconfig')).toBeNull();
  });

  it('checks the stored secret name rule', () => {
    expect(isSecretName('a_b-1')).toBe(true);
    expect(isSecretName('_a')).toBe(false);
    expect(isSecretName('')).toBe(false);
  });
});

describe('the state of a profile (OV4e)', () => {
  const profile = (over: Record<string, unknown>) =>
    ({
      name: 'mac-mini',
      enabled: true,
      health: 'online',
      running: 0,
      max_running: null,
      ...over,
    }) as unknown as RunnerProfile;

  it('takes what the server sent', () => {
    expect(profileState(profile({ state: 'draining', enabled: false }))).toBe('draining');
  });

  it('derives it from the older fields with the same precedence', () => {
    expect(profileState(profile({ retired_at: '2026-11-27T10:00:00.000Z', enabled: false }))).toBe(
      'retired',
    );
    expect(
      profileState(profile({ enabled: false, draining_since: '2026-12-02T14:02:00.000Z' })),
    ).toBe('disabled');
    expect(profileState(profile({ draining_since: '2026-12-02T14:02:00.000Z' }))).toBe('draining');
    expect(profileState(profile({ health: 'never_seen' }))).toBe('never_seen');
    expect(profileState(profile({ health: 'offline' }))).toBe('offline');
    expect(profileState(profile({ running: 2, max_running: 2 }))).toBe('full');
    expect(profileState(profile({ running: 1, max_running: 2 }))).toBe('online');
    expect(profileState(profile({ running: 9 }))).toBe('online');
  });
});

describe('the words around a state', () => {
  const draining = '2026-12-02T14:02:00.000Z';
  const profile = (over: Record<string, unknown>) =>
    ({
      running: 0,
      project_override_count: 0,
      is_default: false,
      ...over,
    }) as unknown as RunnerProfile;

  it('counts running threads', () => {
    expect(threadsRunning(1)).toBe('1 thread is running');
    expect(threadsRunning(2)).toBe('2 threads are running');
  });

  it('puts a small line under the pill for offline, draining and unpaired runners only', () => {
    expect(stateSub(profile({ state: 'offline', last_seen: '2026-12-01T14:05:00.000Z' }))).toBe(
      `Last seen ${clockTime('2026-12-01T14:05:00.000Z')}`,
    );
    expect(stateSub(profile({ state: 'offline', last_seen: null }))).toBeNull();
    expect(stateSub(profile({ state: 'draining', draining_since: draining, running: 2 }))).toBe(
      `Since ${clockTime(draining)} · 2 running`,
    );
    expect(stateSub(profile({ state: 'retired', retired_at: '2026-11-27T10:00:00.000Z' }))).toMatch(
      /^On Nov 2[67]$/,
    );
    expect(stateSub(profile({ state: 'online' }))).toBeNull();
    expect(stateSub(profile({ state: 'disabled' }))).toBeNull();
  });

  it('says how a drain stands, and that an idle drain can be unpaired', () => {
    expect(drainNote(profile({ draining_since: draining, running: 2 }))).toEqual({
      lead: `Draining since ${clockTime(draining)} · 2 running.`,
      rest: 'New threads cannot choose it; running threads finish and suspended ones resume here.',
    });
    expect(drainNote(profile({ draining_since: draining, running: 0 }))).toEqual({
      lead: `Draining since ${clockTime(draining)}.`,
      rest: 'Nothing runs on it now. You can unpair or disable it.',
    });
  });

  it('lists what points at a runner: the instance default and the project defaults', () => {
    expect(pointersTo(profile({}))).toEqual([]);
    expect(pointersTo(profile({ is_default: true, project_override_count: 1 }))).toEqual([
      'It is the instance default.',
      '1 project default names it.',
    ]);
    expect(pointersTo(profile({ project_override_count: 3 }))).toEqual([
      '3 project defaults name it.',
    ]);
  });
});
