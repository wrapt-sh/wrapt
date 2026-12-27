import type { Filter } from '../types';
import { print, type QueryExpression } from './dsl';

export interface FilterChip {
  id: string;
  label: string;
  editable: boolean;
  filter?: Filter;
  text?: string;
}
export function toChips(query: QueryExpression): FilterChip[] {
  const terms =
    query.filter === null ? [] : 'and' in query.filter ? query.filter.and : [query.filter];
  const chips = terms.map((filter, i) => {
    const label = print({ filter, text: null });
    return {
      id: `condition:${String(i)}`,
      label: label ?? 'Saved conditions',
      editable: label !== null,
      filter,
    };
  });
  return query.text === null
    ? chips
    : [...chips, { id: 'text', label: query.text, editable: true, text: query.text }];
}
export function fromChips(chips: readonly FilterChip[]): QueryExpression {
  const terms = chips.flatMap((chip) => (chip.filter ? [chip.filter] : []));
  const words = chips.flatMap((chip) => (chip.text === undefined ? [] : [chip.text]));
  return {
    filter: terms.length > 1 ? { and: terms } : (terms[0] ?? null),
    text: words.length > 0 ? words.join(' ') : null,
  };
}
export const removeChip = (chips: readonly FilterChip[], id: string): FilterChip[] =>
  chips.filter((chip) => chip.id !== id || !chip.editable);
export const replaceChip = (
  chips: readonly FilterChip[],
  id: string,
  filter: Filter,
): FilterChip[] =>
  chips.map((chip) => {
    if (chip.id !== id || !chip.editable) return chip;
    const label = print({ filter, text: null });
    return { id, label: label ?? 'Saved conditions', editable: label !== null, filter };
  });
