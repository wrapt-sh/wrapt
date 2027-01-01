import { describe, expect, it } from 'vitest';
import type { Proposal, ProposalState } from './api';
import { classLabels, outcomeLabels, rejectReasonLabels, stateLabels } from './labels';
import {
  canDecide,
  canRetry,
  canRevert,
  currentFields,
  groupBySource,
  identifies,
  isOutreach,
  matchesLoop,
  outcomeOf,
  queueRows,
  summary,
} from './model';

const now = Date.parse('2026-10-24T09:00:00Z');
const reviewer = { id: 'maya', role: 'member' as const };
const other = { id: 'tom', role: 'member' as const };
const admin = { id: 'admin', role: 'admin' as const };
const guest = { id: 'maya', role: 'guest' as const };
function proposal(changes: Partial<Proposal> = {}): Proposal {
  return {
    id: 'p1',
    key: 'PC-1',
    ref: 'PC-1',
    version: 1,
    class: 'entity_patch',
    kind: 'tasks.edit',
    state: 'pending',
    created_by: 'maya',
    proposer: { type: 'user', user_id: 'maya' },
    reviewers: ['maya'],
    source_ref: 'TH-7',
    target_ref: 'T-1',
    test: false,
    redacted: false,
    created_at: '2026-10-24T08:00:00Z',
    updated_at: '2026-10-24T08:00:00Z',
    expires_at: '2026-11-24T08:00:00Z',
    ...changes,
  };
}

describe('review model', () => {
  it.each([
    ['PC-1', true],
    ['pc-1', true],
    ['0198f0c0-3000-7000-8000-000000000001', true],
    ['0198F0C0-3000-7000-8000-000000000001', true],
    ['PC-2', false],
    ['0198f0c0-3000-7000-8000-000000000002', false],
  ])('@SHL-FR-60 identifies a proposal by key or UUID: %s', (id, matches) => {
    const p = proposal({ id: '0198f0c0-3000-7000-8000-000000000001' });
    expect(identifies(p, id)).toBe(matches);
  });

  it.each([
    [reviewer, true],
    [other, false],
    [admin, true],
    [guest, false],
  ])('@SHL-FR-66 permits a decider or retrier by viewer %j', (viewer, allowed) => {
    expect(canDecide(proposal(), viewer)).toBe(allowed);
    expect(canRetry(proposal({ state: 'failed' }), viewer)).toBe(allowed);
  });

  it.each<Partial<Proposal>>([
    { test: true },
    { decided_by: 'policy' },
    { op: 'apply' },
    { op: 'retry' },
    { op: 'revert' },
  ])('@SHL-FR-62 @SHL-FR-57 blocks deciding and retrying %j', (changes) => {
    expect(canDecide(proposal(changes), admin)).toBe(false);
    expect(canRetry(proposal({ state: 'failed', ...changes }), admin)).toBe(false);
  });

  it('@SHL-FR-62 gates each action by state, including outbound approvals', () => {
    const states: ProposalState[] = [
      'pending',
      'approved',
      'applied',
      'auto_applied',
      'failed',
      'rejected',
      'reverted',
      'expired',
      'withdrawn',
    ];
    for (const state of states) {
      expect(canDecide(proposal({ state }), reviewer)).toBe(state === 'pending');
      expect(canRetry(proposal({ state }), reviewer)).toBe(state === 'failed');
    }
    expect(canDecide(proposal({ class: 'outbound_action' }), reviewer)).toBe(true);
  });

  it.each(['applied', 'auto_applied'] as const)(
    '@SHL-FR-64 allows target writers to revert %s, including exactly 30 days',
    (state) => {
      const p = proposal({
        state,
        applied: { at: new Date(now - 30 * 86400_000).toISOString(), version: 2 },
      });
      for (const viewer of [reviewer, other, admin]) expect(canRevert(p, viewer, now)).toBe(true);
      expect(canRevert(p, guest, now)).toBe(false);
      expect(canRevert(p, reviewer, now + 1)).toBe(false);
      expect(canRevert(p, reviewer, now - 1)).toBe(true);
      expect(canRevert({ ...p, class: 'outbound_action' }, admin, now)).toBe(false);
      expect(canRevert({ ...p, test: true }, admin, now)).toBe(false);
      for (const op of ['apply', 'retry', 'revert'])
        expect(canRevert({ ...p, op }, admin, now)).toBe(false);
      expect(canRevert({ ...p, applied: null }, admin, now)).toBe(false);
      expect(canRevert({ ...p, applied: { at: 'invalid' } }, admin, now)).toBe(false);
      expect(canRevert({ ...p, state: 'pending' }, admin, now)).toBe(false);
    },
  );

  it.each([
    ['pending', 'pending', 'Waiting for review'],
    ['approved', 'applying', 'Applying…'],
    ['applied', 'applied', 'Applied'],
    ['auto_applied', 'auto_applied', 'Applied automatically'],
    ['failed', 'failed', 'Could not apply'],
    ['rejected', 'rejected', 'Rejected'],
    ['reverted', 'reverted', 'Reverted'],
    ['expired', 'expired', 'Expired'],
    ['withdrawn', 'withdrawn', 'Withdrawn'],
  ] as const)('@SHL-FR-62 names the %s outcome', (state, key, text) => {
    expect(outcomeOf(proposal({ state }))).toBe(key);
    expect(outcomeLabels[key]).toBe(text);
    for (const [op, outcome] of [
      ['apply', 'applying'],
      ['retry', 'retrying'],
      ['revert', 'reverting'],
    ] as const)
      expect(outcomeOf(proposal({ state, op }))).toBe(outcome);
  });

  it('@SHL-FR-62 names a policy intent and provides the closed labels', () => {
    expect(outcomeLabels[outcomeOf(proposal({ decided_by: 'policy' }))]).toBe(
      'Being applied automatically',
    );
    expect(Object.keys(stateLabels)).toHaveLength(9);
    expect(Object.keys(classLabels)).toHaveLength(4);
    expect(rejectReasonLabels).toEqual({
      wrong: 'Wrong',
      low_quality: 'Low quality',
      not_needed: 'Not needed',
      duplicate: 'Duplicate',
      other: 'Other',
    });
  });

  it('@SHL-FR-60 makes a bounded plain-text summary without revealing a redacted rationale', () => {
    expect(
      summary(
        proposal({
          rationale_md:
            '\n\n > ## - **Hello** _world_ `code` [[T-2|Sample]] [[TH-7]] [source](https://news.example)\nSecond line',
        }),
      ),
    ).toBe('Hello world code Sample TH-7 source');
    expect(summary(proposal({ rationale_md: '<b>Safe</b> text' }))).toBe('Safe text');
    expect(summary(proposal({ rationale_md: 'x'.repeat(121) }))).toBe(`${'x'.repeat(119)}…`);
    expect(summary(proposal({ rationale_md: 'x'.repeat(120) }))).toHaveLength(120);
    expect(summary(proposal({ redacted: true, rationale_md: 'Secret' }))).toBe(
      `${classLabels.entity_patch} on T-1`,
    );
    expect(summary(proposal({ rationale_md: '\n  ' }))).toBe(`${classLabels.entity_patch} on T-1`);
    expect(
      summary(
        proposal({
          target_ref: null,
          kind: 'tasks.create',
          diff: { class: 'entity_create', entity_kind: 'task', fields: [] },
        }),
      ),
    ).toBe('New entity (task)');
    expect(summary(proposal({ target_ref: null, kind: 'tasks.create' }))).toBe(
      'New entity (tasks.create)',
    );
  });

  it('@SHL-FR-60 groups by the first row and preserves server order', () => {
    const rows = [
      proposal({ key: 'PC-4', source_ref: 'user' }),
      proposal({ key: 'PC-3' }),
      proposal({ key: 'PC-2', source_ref: 'user' }),
      proposal({ key: 'PC-1' }),
    ];
    expect(groupBySource(rows)).toEqual([
      { source: 'user', rows: [rows[0], rows[2]] },
      { source: 'TH-7', rows: [rows[1], rows[3]] },
    ]);
    expect(groupBySource([])).toEqual([]);
  });

  it('@SHL-FR-60 keeps server order across fractional precision and the first duplicate', () => {
    const newer = proposal({ created_at: '2026-10-24T09:00:00.12Z' });
    const older = proposal({ key: 'PC-2', created_at: '2026-10-24T09:00:00.1Z' });
    const duplicate = { ...newer, rationale_md: 'An older page copy' };
    expect(queueRows([newer, older, duplicate])).toEqual([newer, older]);
    expect(queueRows([])).toEqual([]);
  });

  it('@SHL-FR-60 @SHL-FR-57 filters test and loop proposals after deduplicating', () => {
    const test = proposal({ test: true, source_ref: 'L-1/run-1' });
    const outside = proposal({ key: 'PC-2', source_ref: 'L-10' });
    const inside = proposal({ key: 'PC-3', source_ref: 'L-1/run-2' });
    const rows = [test, outside, inside, { ...test, test: false }];
    expect(queueRows(rows)).toEqual([outside, inside]);
    expect(queueRows(rows, 'L-1')).toEqual([inside]);
  });

  it.each([
    ['L-1', true],
    ['L-1/run-2', true],
    ['L-10', false],
    ['L-1x/run-2', false],
    ['TH-7', false],
  ])('@SHL-FR-60 matches loop source %s at a reference boundary', (source_ref, matches) => {
    expect(matchesLoop(proposal({ source_ref }), 'L-1')).toBe(matches);
  });

  it.each([
    null,
    undefined,
    [],
    {},
    { version: 0, fields: {} },
    { version: -1, fields: {} },
    { version: 1.1, fields: {} },
    { version: '2', fields: {} },
    { version: 2, fields: [] },
    { version: 2, fields: null },
  ])('@SHL-FR-63 refuses invalid current field snapshot %j', (current) => {
    expect(currentFields(current)).toBeUndefined();
  });
  it('@SHL-FR-63 accepts a positive version and an object of fields', () => {
    expect(currentFields({ version: 3, fields: { title: null }, extra: true })).toEqual({
      version: 3,
      fields: { title: null },
    });
  });
});

describe('mail: outcome_unknown and outreach.send', () => {
  it('never offers Retry for a send that failed with an unknown outcome', () => {
    const failed = proposal({
      state: 'failed',
      error: { code: 'outcome_unknown', message: 'Gmail may have accepted it.' },
    });
    expect(canRetry(failed, admin)).toBe(false);
    expect(canRetry({ ...failed, error: { code: 'apply_failed', message: 'x' } }, admin)).toBe(
      true,
    );
  });

  it('never offers Revert after an undo with an unknown outcome', () => {
    const at = '2026-10-24T09:00:00Z';
    const applied = proposal({ state: 'applied', class: 'entity_patch', applied: { at } });
    const unknown = { ...applied, error: { code: 'outcome_unknown', message: null } };
    expect(canRevert(applied, admin, Date.parse(at))).toBe(true);
    expect(canRevert(unknown, admin, Date.parse(at))).toBe(false);
  });

  it('recognises the email proposal by kind and outbound diff', () => {
    const email = proposal({
      kind: 'outreach.send',
      class: 'outbound_action',
      diff: { class: 'outbound_action', channel: 'email', text: 'Hi', recipients: ['a@x.example'] },
    });
    expect(isOutreach(email)).toBe(true);
    expect(isOutreach({ ...email, kind: 'loops.post_draft' })).toBe(false);
    expect(isOutreach({ ...email, redacted: true })).toBe(false);
  });
});
