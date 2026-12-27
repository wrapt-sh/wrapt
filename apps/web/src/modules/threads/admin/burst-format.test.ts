import type { RunnerServer, ServerUsage } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import {
  burstUse,
  costLabel,
  costLong,
  costShort,
  dayText,
  durationText,
  isLiveBurst,
  moneyText,
  nextBurstName,
  usageRow,
  usageText,
  whenText,
} from './burst-format';

const UTC = 'UTC';

const usage = (over: Partial<ServerUsage>): ServerUsage => ({
  as_of: '2026-12-05T15:14:00.000Z',
  ...over,
});

const burst = (over: Partial<RunnerServer>): RunnerServer => ({
  id: 's-1',
  name: 'burst-1',
  provider: 'digitalocean',
  region: 'nyc3',
  size: 's-4vcpu-8gb',
  state: 'running',
  profiles: ['burst-1'],
  created_at: '2026-12-05T09:10:00.000Z',
  price_hourly: 0.071,
  burst: true,
  pairing: { state: 'confirmed', fingerprint: 'SHA256:x' },
  ...over,
});

describe('durationText', () => {
  it('counts whole minutes between the two server times', () => {
    expect(durationText('2026-12-05T12:02:00.000Z', '2026-12-05T15:14:00.000Z')).toBe('3 h 12 min');
    expect(durationText('2026-12-05T14:32:00.000Z', '2026-12-05T15:14:00.000Z')).toBe('42 min');
    expect(durationText('2026-12-05T14:14:00.000Z', '2026-12-05T15:14:00.000Z')).toBe('1 h 0 min');
  });

  it('says just now below a minute, and for a start after the reading', () => {
    expect(durationText('2026-12-05T15:13:30.000Z', '2026-12-05T15:14:00.000Z')).toBe('just now');
    expect(durationText('2026-12-05T15:20:00.000Z', '2026-12-05T15:14:00.000Z')).toBe('just now');
  });
});

describe('moneyText', () => {
  it('writes cents, and nothing below a cent', () => {
    expect(moneyText(0.43)).toBe('$0.43');
    expect(moneyText(12)).toBe('$12.00');
    expect(moneyText(0.004)).toBeNull();
  });
});

describe('dates', () => {
  it('writes the day and the time', () => {
    expect(dayText('2026-12-05T08:20:00.000Z', UTC)).toBe('5 Dec');
    expect(whenText('2026-12-05T09:10:00.000Z', UTC)).toBe('5 Dec, 09:10');
  });
});

describe('nextBurstName', () => {
  it('is the first free burst-N', () => {
    expect(nextBurstName([])).toBe('burst-1');
    expect(nextBurstName(['burst-1', 'burst-3', 'do-build-1'])).toBe('burst-2');
    expect(nextBurstName(['burst-1', 'burst-2'])).toBe('burst-3');
  });
});

describe('isLiveBurst', () => {
  it('is a temporary server that is not destroyed, released or failed', () => {
    expect(isLiveBurst(burst({}))).toBe(true);
    expect(isLiveBurst(burst({ state: 'gone' }))).toBe(true);
    for (const state of ['destroyed', 'released', 'failed'] as const)
      expect(isLiveBurst(burst({ state }))).toBe(false);
    expect(isLiveBurst(burst({ burst: false }))).toBe(false);
  });
});

describe('use', () => {
  const idle = burst({
    usage: usage({ idle_since: '2026-12-05T12:02:00.000Z', busy_threads: 0 }),
  });
  const busy = burst({ usage: usage({ busy_threads: 2 }) });

  it('says idle for the time between idle_since and as_of', () => {
    expect(burstUse(idle)).toEqual({ kind: 'idle', since: '2026-12-05T12:02:00.000Z' });
    expect(usageText(idle)).toBe('Idle for 3 h 12 min');
    expect(usageRow(idle)).toEqual(['Idle', 'For 3 h 12 min']);
  });

  it('says busy with the number of threads', () => {
    expect(usageText(busy)).toBe('Busy: 2 threads');
    expect(usageText(burst({ usage: usage({ busy_threads: 1 }) }))).toBe('Busy: 1 thread');
    expect(usageRow(busy)).toEqual(['Busy', '2 threads']);
  });

  it('says just now for an idle time under a minute', () => {
    const fresh = burst({
      usage: usage({ idle_since: '2026-12-05T15:13:40.000Z', busy_threads: 0 }),
    });
    expect(usageText(fresh)).toBe('Idle just now');
    expect(usageRow(fresh)).toEqual(['Idle', 'Just now']);
  });

  it('says not used yet when there is no idle time to measure', () => {
    expect(usageText(burst({ usage: usage({ busy_threads: 0 }) }))).toBe('Not used yet');
    expect(usageText(burst({}))).toBe('Not used yet');
  });

  it('says not paired yet until the pairing is confirmed', () => {
    for (const state of ['requested', 'creating'] as const)
      expect(usageText(burst({ state, pairing: null }))).toBe('Not paired yet');
    expect(usageText(burst({ pairing: null }))).toBe('Not paired yet');
    expect(usageText(burst({ pairing: { state: 'pending', fingerprint: 'SHA256:x' } }))).toBe(
      'Not paired yet',
    );
    expect(usageRow(burst({ pairing: null }))).toEqual(['Use', 'Not paired yet']);
  });

  it('keeps the usage of a server whose first pairing was replaced by a key rotation', () => {
    const rotated = burst({
      pairing: { state: 'replaced', fingerprint: 'SHA256:x' },
      usage: usage({ busy_threads: 2 }),
    });
    expect(usageText(rotated)).toBe('Busy: 2 threads');
    expect(usageRow(rotated)).toEqual(['Busy', '2 threads']);
  });

  it('says what an ending server is', () => {
    expect(usageText(burst({ state: 'gone' }))).toBe('Deleted outside Wrapt');
    expect(usageText(burst({ state: 'destroying' }))).toBe('Being removed');
    expect(usageRow(burst({ state: 'destroying' }))).toBeNull();
  });
});

describe('cost', () => {
  it('writes a growing cost with its basis', () => {
    const server = burst({
      usage: usage({ cost_so_far: 0.43, cost_state: 'growing', price_hourly: 0.071 }),
    });
    expect(costShort(server)).toBe('About $0.43 so far');
    expect(costLong(server, UTC)).toBe(
      'About $0.43 so far, an estimate from DigitalOcean’s listed price of $0.071 an hour since 5 Dec, 09:10',
    );
    expect(costLabel(server)).toBe('Cost so far');
  });

  it('says less than a cent', () => {
    const server = burst({ usage: usage({ cost_so_far: 0.004, cost_state: 'growing' }) });
    expect(costShort(server)).toBe('Less than $0.01 so far');
    expect(costLong(server, UTC)).toMatch(/^Less than \$0\.01 so far, an estimate/);
  });

  it('writes a final cost, stopped at removal', () => {
    const server = burst({
      state: 'destroyed',
      destroyed_at: '2026-12-05T08:20:00.000Z',
      usage: usage({ cost_so_far: 0.59, cost_state: 'final' }),
    });
    expect(costLong(server, UTC)).toBe(
      'Final cost about $0.59, stopped when it was removed on 5 Dec.',
    );
    expect(costLabel(server)).toBe('Final cost');
  });

  it('says a final cost of a server deleted outside Wrapt', () => {
    const server = burst({
      state: 'gone',
      usage: usage({ cost_so_far: 0.2, cost_state: 'final' }),
    });
    expect(costLong(server, UTC)).toBe(
      'Final cost about $0.20, stopped when it was deleted outside Wrapt.',
    );
  });

  it('writes at least for a server released by hand, and that charges continue', () => {
    const server = burst({
      state: 'released',
      destroyed_at: '2026-12-05T08:00:00.000Z',
      usage: usage({ cost_so_far: 0.36, cost_state: 'at_least' }),
    });
    expect(costLong(server, UTC)).toBe(
      'At least $0.36, counted up to its release on 5 Dec, 08:00. Charges continue until the server is deleted at DigitalOcean, and Wrapt cannot see them stop.',
    );
  });

  it('says where the price is when Wrapt does not know it', () => {
    const aws = burst({ provider: 'aws', price_hourly: null, usage: usage({}) });
    expect(costShort(aws)).toBe('The price is in your AWS account');
    expect(costLong(aws, UTC)).toBe('The price is in your AWS account. Wrapt does not know it.');
  });

  it('says there is no cost when nothing was created at the provider', () => {
    const server = burst({ state: 'creating', pairing: null, usage: usage({}) });
    expect(costShort(server)).toBe('No cost yet');
    expect(costLong(server, UTC)).toBe('Nothing was created at DigitalOcean, so there is no cost.');
  });
});
