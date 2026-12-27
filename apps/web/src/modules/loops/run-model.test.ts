import { describe, expect, it } from 'vitest';
import {
  describeLogEntry,
  outputStateLabel,
  skipReasonText,
  tokenParts,
  triggerText,
} from './run-model';
import type { Run, RunLogEntry } from './types';

const entry = (kind: string, payload: unknown, seq = 1): RunLogEntry => ({
  seq,
  at: '2026-10-20T09:14:00Z',
  kind,
  payload,
});

describe('describeLogEntry (D12)', () => {
  it('words a status change, with the error in words when the run ended on one', () => {
    expect(describeLogEntry(entry('status', { status: 'running' }))).toEqual({ title: 'Started' });
    expect(describeLogEntry(entry('status', { status: 'succeeded', error_class: null }))).toEqual({
      title: 'Ended: Done',
    });
    expect(
      describeLogEntry(entry('status', { status: 'failed', error_class: 'limit_exceeded' })),
    ).toEqual({ title: 'Ended: Failed', detail: 'The run hit its tool-call limit' });
  });

  it('words a retry', () => {
    const line = describeLogEntry(
      entry('retry', { step: 'agent', class: 'executor_error', attempt: 2, resume_at: 'x' }),
    );
    expect(line.title).toBe('Waiting to retry');
    expect(line.detail).toBe('Step agent, attempt 2: The run stopped on an error');
  });

  it('words a tool call with its arguments and a result with its size', () => {
    const call = describeLogEntry(
      entry('tool.call', { tool: 'notes.create', args: { title: 'Digest' } }),
    );
    expect(call.title).toBe('Called Create notes');
    expect(call.detail).toBe('{"title":"Digest"}');
    const result = describeLogEntry(
      entry('tool.result', { tool: 'notes.create', outcome: 'ok', value: { id: 'N-1' } }),
    );
    expect(result.title).toBe('Create notes returned');
    expect(result.detail).toBe('ok · 12 characters');
    const failed = describeLogEntry(
      entry('tool.result', { tool: 'notes.create', error: 'denied', message: 'No access' }),
    );
    expect(failed).toEqual({ title: 'Create notes failed', detail: 'No access' });
  });

  it('shortens very long arguments', () => {
    const line = describeLogEntry(
      entry('tool.call', { tool: 'x.y', args: { a: 'z'.repeat(500) } }),
    );
    expect((line.detail ?? '').length).toBeLessThanOrEqual(241);
    expect(line.detail?.endsWith('…')).toBe(true);
  });

  it('words the agent message, an output, a digest, the host and a denied request', () => {
    expect(describeLogEntry(entry('message.agent', { text: 'Reading.' }))).toEqual({
      title: 'Agent',
      detail: 'Reading.',
    });
    expect(
      describeLogEntry(entry('output', { kind: 'entity_patch', state: 'pending', tool: 'x.y' })),
    ).toEqual({ title: 'Output: Field change', detail: 'Waiting for review' });
    expect(
      describeLogEntry(entry('digest', { tasks_read: 12, notes_read: 7, restricted: 2 })),
    ).toEqual({ title: 'Read the work', detail: '12 tasks, 7 notes, 2 not allowed to be read' });
    expect(describeLogEntry(entry('host.started', { thread: 'TH-4' }))).toEqual({
      title: 'Machine started',
      thread: 'TH-4',
    });
    expect(describeLogEntry(entry('sandbox.finished', { succeeded: false }))).toEqual({
      title: 'Machine finished',
      detail: 'It did not succeed',
    });
    expect(
      describeLogEntry(
        entry('egress.denied', { host: 'evil.example', port: 443, reason: 'not allowed' }),
      ),
    ).toEqual({ title: 'Blocked a request', detail: 'evil.example:443 (not allowed)' });
  });

  it('shows an unknown kind with its JSON', () => {
    expect(describeLogEntry(entry('future.thing', { a: 1 }))).toEqual({
      title: 'future.thing',
      detail: '{"a":1}',
    });
  });
});

describe('words for the run page', () => {
  it('says the state of an output', () => {
    expect(outputStateLabel('pending')).toBe('Waiting for review');
    expect(outputStateLabel('test')).toBe('Test only');
    expect(outputStateLabel('applied')).toBe('Applied');
  });

  it('says how a run started', () => {
    const run = (p: Partial<Run>) =>
      ({ trigger_kind: 'manual', queued_at: '2026-10-20T08:00:00Z', ...p }) as Run;
    expect(triggerText(run({}))).toBe('Manual');
    expect(triggerText(run({ trigger_kind: 'cron' }), { timeZone: 'UTC' })).toBe(
      'Scheduled for Oct 20 08:00',
    );
  });

  it('says why a run was skipped', () => {
    expect(skipReasonText('skip_if_running')).toBe('A run was already in progress');
    expect(skipReasonText('queue_full')).toBe('The queue was full');
    expect(skipReasonText('frozen')).toBe('Loops were frozen');
    expect(skipReasonText('whatever')).toBe('Not started');
  });

  it('splits the tokens into what the usage reports', () => {
    expect(
      tokenParts({ input_tokens: 8000, output_tokens: 2000, cache_read_tokens: 1500 }),
    ).toEqual({ total: 10000, parts: ['8k in', '2k out', '1.5k cached'] });
    expect(tokenParts({})).toEqual({ total: 0, parts: [] });
    expect(tokenParts(null)).toEqual({ total: 0, parts: [] });
  });
});
