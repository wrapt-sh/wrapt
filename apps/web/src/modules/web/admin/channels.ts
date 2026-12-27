import type {
  ChannelOp,
  ChannelPredicate,
  ChannelRule,
  SignalField,
} from '@wrapt/api-client/platform';

/*
 * Channel rules in words (DT5a A12, D4): `Paid Search — click id is gclid, gbraid, wbraid or
 * msclkid, or utm_medium is cpc, ppc or paid_search`. Pure and unit-tested.
 */

export const FIELDS: readonly { value: SignalField; label: string }[] = [
  { value: 'utm_source', label: 'utm_source' },
  { value: 'utm_medium', label: 'utm_medium' },
  { value: 'utm_campaign', label: 'utm_campaign' },
  { value: 'click_id_type', label: 'click id' },
  { value: 'referrer_domain', label: 'referrer domain' },
  { value: 'referrer_class', label: 'referrer class' },
];

export const OPS: readonly { value: ChannelOp; label: string }[] = [
  { value: 'in', label: 'is one of' },
  { value: 'not_in', label: 'is not one of' },
  { value: 'empty', label: 'is empty' },
  { value: 'not_empty', label: 'is not empty' },
  { value: 'domain_in', label: 'domain is one of' },
];

export const fieldLabel = (field: SignalField): string =>
  FIELDS.find((f) => f.value === field)?.label ?? field;

/** `a`, `a or b`, `a, b or c`. */
export function orList(values: readonly string[]): string {
  if (values.length <= 1) return values.join('');
  return `${values.slice(0, -1).join(', ')} or ${values[values.length - 1] ?? ''}`;
}

export const needsValues = (op: ChannelOp): boolean => op !== 'empty' && op !== 'not_empty';

/** One condition: `click id is gclid or gbraid`. */
export function predicateWords(p: ChannelPredicate): string {
  const field = fieldLabel(p.field);
  const values = orList(p.values ?? []);
  switch (p.op) {
    case 'in':
      return `${field} is ${values}`;
    case 'not_in':
      return `${field} is not ${values}`;
    case 'empty':
      return `${field} is empty`;
    case 'not_empty':
      return `${field} is not empty`;
    case 'domain_in':
      return `${field} is the domain ${values}`;
  }
}

/** The groups of a rule: AND inside a group, OR between groups. */
export function whenWords(when: ChannelRule['when']): string {
  return when.map((group) => group.map(predicateWords).join(' and ')).join(', or ');
}

export const ruleWords = (rule: ChannelRule): string => `${rule.channel} — ${whenWords(rule.when)}`;

export const FALLBACK = 'Other';
export const MAX_RULES = 30;
export const NAME_PATTERN = /^[A-Za-z0-9 &/+-]{1,40}$/;
