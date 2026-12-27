import { Button, Icon, Input } from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { OPERATORS } from '../format';
import { rowError } from '../errors';
import type { MatchFilter, MatchOp } from '../types';
import { Choice } from './parts';
import { newRuleId } from './RulesEditor';

export type FilterField = 'path' | 'host' | 'property';

export interface FilterRow {
  id: number;
  field: FilterField;
  /** The property key, for `field: 'property'` (`properties.<key>`). */
  key: string;
  op: MatchOp;
  value: string;
}

export const MAX_FILTERS = 10;

const FIELDS: readonly { value: FilterField; label: string }[] = [
  { value: 'path', label: 'Path' },
  { value: 'host', label: 'Host' },
  { value: 'property', label: 'Property' },
];

export const blankFilter = (): FilterRow => ({
  id: newRuleId(),
  field: 'path',
  key: '',
  op: 'eq',
  value: '',
});

export const filterRowsOf = (filters: readonly MatchFilter[] | undefined): FilterRow[] =>
  (filters ?? []).map((f) =>
    f.field.startsWith('properties.')
      ? {
          id: newRuleId(),
          field: 'property',
          key: f.field.slice('properties.'.length),
          op: f.op,
          value: f.value,
        }
      : {
          id: newRuleId(),
          field: f.field === 'host' ? 'host' : 'path',
          key: '',
          op: f.op,
          value: f.value,
        },
  );

export const filtersOf = (rows: readonly FilterRow[]): MatchFilter[] =>
  rows.map((r) => ({
    field: r.field === 'property' ? `properties.${r.key}` : r.field,
    op: r.op,
    value: r.value,
  }));

/** The filters of an event goal: up to 10 conditions on `path`, `host` or a property (D2). */
export function FiltersEditor({
  filters,
  onChange,
  errors,
  prefix,
  disabled,
}: {
  filters: readonly FilterRow[];
  onChange: (rows: FilterRow[]) => void;
  errors: ReadonlyMap<string, string>;
  /** The JSON pointer of the filter list, `/definition/filters`. */
  prefix: string;
  disabled: boolean;
}) {
  const set = (id: number, patch: Partial<FilterRow>): void => {
    onChange(filters.map((f) => (f.id === id ? { ...f, ...patch } : f)));
  };
  return (
    <fieldset className="flex min-w-0 flex-col gap-2">
      <legend className="mb-1 text-sm font-medium text-fg-2">Filters</legend>
      {filters.map((filter, i) => {
        const n = String(i + 1);
        const error = rowError(errors, `${prefix}/${String(i)}`);
        return (
          <div key={filter.id} className="flex min-w-0 flex-col gap-1">
            <div role="group" aria-label={`Filter ${n}`} className="flex items-center gap-2">
              <Choice
                label={`Filter ${n} field`}
                value={filter.field}
                options={FIELDS}
                disabled={disabled}
                invalid={error !== undefined}
                className="w-28 shrink-0"
                onChange={(field) => {
                  set(filter.id, { field });
                }}
              />
              {filter.field === 'property' ? (
                <Input
                  aria-label={`Filter ${n} property key`}
                  className="w-28 shrink-0 font-mono"
                  value={filter.key}
                  disabled={disabled}
                  placeholder="plan"
                  onChange={(e) => {
                    set(filter.id, { key: e.target.value });
                  }}
                />
              ) : null}
              <Choice
                label={`Filter ${n} operator`}
                value={filter.op}
                options={OPERATORS}
                disabled={disabled}
                className="w-40 shrink-0"
                onChange={(op) => {
                  set(filter.id, { op });
                }}
              />
              <Input
                aria-label={`Filter ${n} value`}
                aria-invalid={error !== undefined || undefined}
                className="min-w-0 flex-1"
                value={filter.value}
                disabled={disabled}
                placeholder="value"
                onChange={(e) => {
                  set(filter.id, { value: e.target.value });
                }}
              />
              {disabled ? null : (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label={`Remove filter ${n}`}
                  onClick={() => {
                    onChange(filters.filter((f) => f.id !== filter.id));
                  }}
                >
                  <Icon icon={X} size={14} />
                </Button>
              )}
            </div>
            {error ? <p className="text-xs text-bad-ink">{error}</p> : null}
          </div>
        );
      })}
      {filters.length === 0 && disabled ? <p className="text-sm text-fg-3">No filters</p> : null}
      {disabled ? null : (
        <div>
          <Button
            type="button"
            size="sm"
            disabled={filters.length >= MAX_FILTERS}
            onClick={() => {
              onChange([...filters, blankFilter()]);
            }}
          >
            <Icon icon={Plus} size={14} />
            Add filter
          </Button>
        </div>
      )}
    </fieldset>
  );
}
