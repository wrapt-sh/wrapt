import { describe, expect, it } from 'vitest';
import {
  bulkAcceptable,
  confidenceText,
  decisionText,
  mentionedRefs,
  orderShown,
  valueText,
  type Shown,
} from './review-model';
import type { Proposal } from './proposals';

type Row = {
  field: string;
  label?: string;
  before?: unknown;
  after?: unknown;
  confidence?: number | null;
};

const patch = (n: number, rows: Row[], confidence: number | null = null): Shown => ({
  item: { proposal_ref: `PC-${String(n)}`, run_ref: 'L-1/run-3', kind: 'entity_patch' },
  proposal: {
    key: `PC-${String(n)}`,
    class: 'entity_patch',
    confidence,
    diff: {
      class: 'entity_patch',
      rows: rows.map((r) => ({
        label: r.field,
        value_type: 'text',
        before: null,
        after: 'x',
        ...r,
      })),
    },
  } as unknown as Proposal,
});

const post = (n: number): Shown => ({
  item: { proposal_ref: `PC-${String(n)}`, run_ref: 'L-4/run-3', kind: 'outbound_action' },
  proposal: {
    key: `PC-${String(n)}`,
    class: 'outbound_action',
    diff: { class: 'outbound_action', channel: 'X', text: 'hi' },
  } as unknown as Proposal,
});

describe('orderShown (D8)', () => {
  it('lists the field proposals first, then the cards, each in the API order', () => {
    const list = [post(5), patch(1, [{ field: 'a' }]), post(6), patch(2, [{ field: 'b' }])];
    expect(orderShown(list).map((s) => s.proposal.key)).toEqual(['PC-1', 'PC-2', 'PC-5', 'PC-6']);
  });
});

describe('bulkAcceptable (D8)', () => {
  const developers = (n: number, confidence: number) =>
    patch(n, [{ field: 'developers', confidence }]);

  it('takes the visible field proposals of the same single field at or above the threshold', () => {
    const all = [
      developers(1, 0.9),
      developers(2, 0.8),
      developers(3, 0.79),
      patch(4, [{ field: 'industry', confidence: 0.95 }]),
      post(5),
    ];
    const taken = bulkAcceptable(all[0] as Shown, all, 0.8);
    expect(taken.map((s) => s.proposal.key)).toEqual(['PC-1', 'PC-2']);
  });

  it('does nothing when the selected proposal itself is below the threshold', () => {
    const all = [developers(1, 0.7), developers(2, 0.9)];
    expect(bulkAcceptable(all[0] as Shown, all, 0.8)).toEqual([]);
  });

  it('never takes a proposal with two fields, selected or not', () => {
    const two = patch(1, [
      { field: 'developers', confidence: 0.95 },
      { field: 'industry', confidence: 0.95 },
    ]);
    const one = developers(2, 0.95);
    expect(bulkAcceptable(two, [two, one], 0.8)).toEqual([]);
    expect(bulkAcceptable(one, [two, one], 0.8).map((s) => s.proposal.key)).toEqual(['PC-2']);
  });

  it('never takes a proposal with mixed confidences', () => {
    const mixed = patch(1, [
      { field: 'developers', confidence: 0.95 },
      { field: 'developers', confidence: 0.5 },
    ]);
    const one = developers(2, 0.95);
    expect(bulkAcceptable(mixed, [mixed, one], 0.8)).toEqual([]);
    expect(bulkAcceptable(one, [mixed, one], 0.8).map((s) => s.proposal.key)).toEqual(['PC-2']);
  });

  it('reads a row without a confidence from the proposal, and none at all fails the threshold', () => {
    const inherited = patch(1, [{ field: 'developers' }], 0.9);
    const unknown = patch(2, [{ field: 'developers' }], null);
    expect(bulkAcceptable(inherited, [inherited, unknown], 0.8).map((s) => s.proposal.key)).toEqual(
      ['PC-1'],
    );
    expect(bulkAcceptable(unknown, [inherited, unknown], 0.8)).toEqual([]);
  });

  it('never takes a card, and nothing without a threshold', () => {
    const one = developers(1, 0.95);
    expect(bulkAcceptable(post(5), [one, post(5)], 0.8)).toEqual([]);
    expect(bulkAcceptable(one, [one], null)).toEqual([]);
    expect(bulkAcceptable(one, [one], undefined)).toEqual([]);
  });
});

describe('words for values', () => {
  it('shows a confidence as a rounded percentage, a dash without one', () => {
    expect(confidenceText(0.64)).toBe('64%');
    expect(confidenceText(0.995)).toBe('100%');
    expect(confidenceText(null)).toBe('–');
    expect(confidenceText(undefined)).toBe('–');
  });

  it('shows a value of any shape as text', () => {
    expect(valueText('Linear')).toBe('Linear');
    expect(valueText(85)).toBe('85');
    expect(valueText(true)).toBe('Yes');
    expect(valueText(null)).toBe('–');
    expect(valueText(undefined)).toBe('–');
    expect(valueText(['a', 'b'])).toBe('a, b');
    expect(valueText({ a: 1 })).toBe('{"a":1}');
  });

  it('finds the refs a text mentions once each', () => {
    expect(mentionedRefs('Draft about [[T-197]] and [[T-205|the gate]], again [[T-197]].')).toEqual(
      ['T-197', 'T-205'],
    );
    expect(mentionedRefs(null)).toEqual([]);
  });
});

describe('decisionText', () => {
  it('words a field decision with the field labels', () => {
    const p = patch(1, [
      { field: 'developers', label: 'Developers' },
      { field: 'x', label: 'Industry' },
    ]);
    expect(decisionText(p.proposal, 'approve')).toBe('Developers, Industry updated');
    expect(decisionText(p.proposal, 'reject')).toBe('Developers, Industry kept as is');
  });

  it('words a post decision with its channel', () => {
    expect(decisionText(post(2).proposal, 'approve')).toBe('X post approved');
    expect(decisionText(post(2).proposal, 'reject')).toBe('X draft discarded');
  });

  it('has plain words for the rest', () => {
    const other = { diff: { class: 'long_text' } } as unknown as Proposal;
    expect(decisionText(other, 'approve')).toBe('Change accepted');
    expect(decisionText(other, 'reject')).toBe('Draft discarded');
  });
});
