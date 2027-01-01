import { describe, expect, it } from 'vitest';
import type { RunnerOption, RunnerRef } from '@wrapt/api-client/platform';
import {
  continueBranch,
  continueMode,
  continueRunners,
  preselectRunner,
  runnerPillText,
  runnerSelectable,
  runnerWaitText,
  runnerSlots,
  runnerStateLabel,
  runnerStateText,
  runnerStateTone,
  runnerWhyNot,
  type RunnerStateFacts,
} from './runner-state';

const at = (hh: number, mm: number): string => new Date(2026, 11, 2, hh, mm).toISOString();

describe('runner state words (OV4e, mockup rnStatePill and rnStateText)', () => {
  it('names every state, Disabled for admins and Turned off for members', () => {
    expect(runnerStateLabel('online')).toBe('Online');
    expect(runnerStateLabel('full')).toBe('Full');
    expect(runnerStateLabel('offline')).toBe('Offline');
    expect(runnerStateLabel('never_seen')).toBe('Never connected');
    expect(runnerStateLabel('draining')).toBe('Draining');
    expect(runnerStateLabel('retired')).toBe('Unpaired');
    expect(runnerStateLabel('disabled')).toBe('Turned off');
    expect(runnerStateLabel('disabled', 'admin')).toBe('Disabled');
  });

  it('says the state in words for the header popover', () => {
    expect(runnerStateText({ state: 'online', running: 2, max_running: 4 })).toBe(
      'Online · 2 of 4 running',
    );
    expect(runnerStateText({ state: 'online', running: 1, max_running: null })).toBe(
      'Online · 1 running',
    );
    expect(runnerStateText({ state: 'full', running: 4, max_running: 4 })).toBe('Full (4/4)');
    expect(runnerStateText({ state: 'offline', last_seen: at(14, 5) })).toBe(
      'Offline · last seen 14:05',
    );
    expect(runnerStateText({ state: 'offline', last_seen: null })).toBe('Offline');
    expect(runnerStateText({ state: 'never_seen' })).toBe('Never connected');
    expect(runnerStateText({ state: 'draining', running: 2 })).toBe('Draining');
    expect(runnerStateText({ state: 'disabled' })).toBe('Turned off');
    expect(runnerStateText({ state: 'retired' })).toBe('Unpaired');
  });

  it('shows slots only for an online or full runner with a cap', () => {
    expect(runnerSlots({ state: 'online', running: 2, max_running: 4 })).toBe('2/4');
    expect(runnerSlots({ state: 'full', running: 4, max_running: 4 })).toBe('4/4');
    expect(runnerSlots({ state: 'online', running: 2, max_running: null })).toBeNull();
    expect(runnerSlots({ state: 'offline', running: 0, max_running: 4 })).toBeNull();
  });

  it('marks Full and Draining with the warning ink and leaves Never connected and Unpaired outlined', () => {
    expect(runnerStateTone('online')).toEqual({ variant: 'run', warn: false });
    expect(runnerStateTone('full')).toEqual({ variant: 'idle', warn: true });
    expect(runnerStateTone('draining')).toEqual({ variant: 'idle', warn: true });
    expect(runnerStateTone('offline')).toEqual({ variant: 'idle', warn: false });
    expect(runnerStateTone('never_seen')).toEqual({ variant: 'draft', warn: false });
    expect(runnerStateTone('retired')).toEqual({ variant: 'draft', warn: false });
  });

  it('lets new threads choose only runners that take them, and says why a default cannot be used', () => {
    expect(runnerSelectable('online')).toBe(true);
    expect(runnerSelectable('full')).toBe(true);
    expect(runnerSelectable('offline')).toBe(true);
    expect(runnerSelectable('never_seen')).toBe(true);
    expect(runnerSelectable('draining')).toBe(false);
    expect(runnerSelectable('disabled')).toBe(false);
    expect(runnerSelectable('retired')).toBe(false);
    expect(runnerWhyNot('draining')).toBe('is draining');
    expect(runnerWhyNot('disabled')).toBe('is turned off');
    expect(runnerWhyNot('retired')).toBe('was unpaired');
    expect(runnerWhyNot('online')).toBeNull();
  });
});

describe('a runner that starts again', () => {
  const inMinutes = (n: number): string => new Date(Date.now() + n * 60_000 - 5_000).toISOString();
  const starting = (minutes: number): RunnerStateFacts => ({
    state: 'offline',
    last_seen: '2026-12-01T14:05:00.000Z',
    starting_until: inMinutes(minutes),
  });

  it('says so and about how long, in the pill and in the sentence', () => {
    for (const say of [runnerPillText, runnerStateText]) {
      expect(say(starting(14))).toBe('Starting, about 14 min');
      expect(say(starting(1))).toBe('Starting, about 1 min');
      // Late, and not there yet.
      expect(say(starting(-2))).toBe('Starting, about 1 min');
    }
  });

  it('keeps the word of its state when the runner does not start', () => {
    expect(runnerPillText({ state: 'offline', starting_until: null })).toBe('Offline');
    expect(runnerPillText({ state: 'disabled', starting_until: inMinutes(3) }, 'admin')).toBe(
      'Disabled',
    );
    expect(runnerPillText({ state: 'online' })).toBe('Online');
  });
});

describe('the runner the New thread dialog starts with (plan D2)', () => {
  const option = (name: string, state: RunnerOption['state']): RunnerOption => ({
    name,
    kind: 'docker',
    state,
    running: 0,
  });
  const ref = (name: string, state: RunnerRef['state'], allowed = true): RunnerRef => ({
    name,
    state,
    allowed,
  });
  const runners = [
    option('lab-docker', 'online'),
    option('k8s-prod', 'online'),
    option('edge-arm', 'draining'),
  ];

  it('preselects the project default, else the instance default', () => {
    expect(
      preselectRunner(runners, ref('k8s-prod', 'online'), ref('lab-docker', 'online')),
    ).toEqual({ name: 'k8s-prod', note: null });
    expect(preselectRunner(runners, null, ref('lab-docker', 'online'))).toEqual({
      name: 'lab-docker',
      note: null,
    });
    expect(preselectRunner(runners, undefined, ref('lab-docker', 'online'))).toEqual({
      name: 'lab-docker',
      note: null,
    });
  });

  it('preselects a default that is full or offline: the dialog then says the thread will wait', () => {
    const list = [option('mac-mini', 'full'), option('build-box', 'offline')];
    expect(preselectRunner(list, null, ref('mac-mini', 'full')).name).toBe('mac-mini');
    expect(preselectRunner(list, null, ref('build-box', 'offline')).name).toBe('build-box');
  });

  it('preselects nothing and says why when the default cannot be used', () => {
    expect(preselectRunner(runners, null, ref('edge-arm', 'draining'))).toEqual({
      name: null,
      note: 'edge-arm is draining; pick a runner.',
    });
    expect(preselectRunner(runners, null, ref('lab-docker', 'disabled')).note).toBe(
      'lab-docker is turned off; pick a runner.',
    );
    expect(preselectRunner(runners, null, ref('lab-docker', 'retired')).note).toBe(
      'lab-docker was unpaired; pick a runner.',
    );
    expect(preselectRunner(runners, null, ref('lab-docker', 'online', false)).note).toBe(
      'You may not use lab-docker; pick a runner.',
    );
    expect(preselectRunner(runners, null, null).note).toBe('No default runner; pick a runner.');
  });

  it('does not fall back to the instance default when the project default cannot be used', () => {
    expect(
      preselectRunner(runners, ref('edge-arm', 'draining'), ref('lab-docker', 'online')).name,
    ).toBeNull();
  });

  it('says the thread will wait for a full, offline or never connected runner only', () => {
    const base = { kind: 'docker', running: 0 };
    expect(
      runnerWaitText({ ...base, name: 'mac-mini', state: 'full', running: 2, max_running: 2 }),
    ).toBe('mac-mini is full (2/2); the thread will start when a slot frees.');
    expect(
      runnerWaitText({ ...base, name: 'build-box', state: 'offline', last_seen: at(14, 5) }),
    ).toBe('build-box is offline (last seen 14:05); the thread will start when it reconnects.');
    expect(runnerWaitText({ ...base, name: 'spare-vm', state: 'never_seen' })).toBe(
      'spare-vm has not connected yet; the thread will start when it connects.',
    );
    expect(runnerWaitText({ ...base, name: 'lab-docker', state: 'online' })).toBeNull();
  });
});

describe('continue on another runner (OV4e D7)', () => {
  it('moves a thread that has not started and continues one with a sandbox', () => {
    expect(continueMode({ sandbox: null })).toBe('moved');
    expect(continueMode({ sandbox: { id: 'th-12' } as never })).toBe('continued');
  });

  it('names the work branch of the first repository, none without a repository', () => {
    const repo = {
      repo: 'harness',
      branch: 'th-12/fix',
      base_branch: 'main',
      created_branch: true,
    };
    expect(continueBranch({ repos: [repo] })).toBe('th-12/fix');
    expect(continueBranch({ repos: [] })).toBeNull();
  });

  it('lists every runner but the one the thread waits for', () => {
    const runners = [{ name: 'a' }, { name: 'b' }, { name: 'c' }] as RunnerOption[];
    expect(continueRunners(runners, 'b').map((r) => r.name)).toEqual(['a', 'c']);
    expect(continueRunners(runners, null).map((r) => r.name)).toEqual(['a', 'b', 'c']);
  });
});
