import { describe, expect, it } from 'vitest';
import { orList, predicateWords, ruleWords } from './channels';

describe('channel rules in words (DT5a A12)', () => {
  it('joins values with commas and a final or', () => {
    expect(orList(['a'])).toBe('a');
    expect(orList(['a', 'b'])).toBe('a or b');
    expect(orList(['a', 'b', 'c'])).toBe('a, b or c');
  });

  it('writes each operator', () => {
    expect(predicateWords({ field: 'utm_medium', op: 'in', values: ['cpc'] })).toBe(
      'utm_medium is cpc',
    );
    expect(predicateWords({ field: 'referrer_class', op: 'not_in', values: ['a', 'b'] })).toBe(
      'referrer class is not a or b',
    );
    expect(predicateWords({ field: 'utm_source', op: 'empty' })).toBe('utm_source is empty');
    expect(predicateWords({ field: 'referrer_domain', op: 'not_empty' })).toBe(
      'referrer domain is not empty',
    );
    expect(
      predicateWords({ field: 'referrer_domain', op: 'domain_in', values: ['x.example'] }),
    ).toBe('referrer domain is the domain x.example');
  });

  it('ANDs inside a group and ORs between groups', () => {
    expect(
      ruleWords({
        channel: 'Paid Search',
        when: [
          [{ field: 'click_id_type', op: 'in', values: ['gclid', 'gbraid', 'wbraid', 'msclkid'] }],
          [{ field: 'utm_medium', op: 'in', values: ['cpc', 'ppc', 'paid_search'] }],
        ],
      }),
    ).toBe(
      'Paid Search — click id is gclid, gbraid, wbraid or msclkid, or utm_medium is cpc, ppc or paid_search',
    );
  });
});
