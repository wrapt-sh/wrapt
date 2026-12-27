import { describe, expect, it } from 'vitest';
import { fromChips, toChips, removeChip, replaceChip } from './chips';
import { parse } from './dsl';
describe('filter chips (A5)', () => {
  it('keeps decimal conditions editable and round-trips them (M1)', () => {
    const expression = {
      filter: { field: 'custom.expected_effect', op: 'gte' as const, value: 0.25 },
      text: null,
    };
    const chips = toChips(expression);
    expect(chips[0]).toMatchObject({ label: 'custom.expected_effect>=0.25', editable: true });
    expect(fromChips(chips)).toEqual(expression);
    expect(
      replaceChip(chips, 'condition:0', {
        field: 'custom.expected_effect',
        op: 'lt',
        value: 1e-7,
      })[0],
    ).toMatchObject({ label: 'custom.expected_effect<1e-7', editable: true });
  });
  it('round-trips parsed conditions, same-field OR and text; edits and removes a chip', () => {
    const query = parse('status:todo,in_progress title:one,two "checkout"');
    if ('error' in query) throw new Error(query.error);
    const chips = toChips(query);
    expect(chips.map((c) => c.label)).toEqual([
      'status:todo,in_progress',
      'title:one,two',
      'checkout',
    ]);
    expect(fromChips(chips)).toEqual(query);
    expect(fromChips(removeChip(chips, chips[1]?.id ?? ''))).toEqual(
      parse('status:todo,in_progress checkout'),
    );
    expect(
      fromChips(
        replaceChip(chips, chips[0]?.id ?? '', { field: 'status', op: 'eq', value: 'done' }),
      ),
    ).toEqual(parse('status:done title:one,two checkout'));
  });
  it('retains non-DSL conditions as a fixed chip', () => {
    const filter = { field: 'assignee', op: 'is_null' } as const;
    const chips = toChips({ filter, text: 'checkout' });
    expect(chips[0]).toMatchObject({ editable: false, label: 'Saved conditions' });
    expect(fromChips(chips)).toEqual({ filter, text: 'checkout' });
  });
});
