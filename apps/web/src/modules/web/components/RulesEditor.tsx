import { Button, Icon, Input } from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { MAX_RULES, OPERATORS, RULE_FIELDS } from '../format';
import { rowError } from '../errors';
import type { MatchOp, RuleField } from '../types';
import { Choice } from './parts';

export interface RuleRow {
  id: number;
  field: RuleField;
  op: MatchOp;
  value: string;
}

let next = 1;
export const newRuleId = (): number => next++;
export const blankRule = (): RuleRow => ({
  id: newRuleId(),
  field: 'data_track',
  op: 'eq',
  value: '',
});

/** The rules editor of a virtual event: 1 to 10 rows of field, operator and value (D3). */
export function RulesEditor({
  rules,
  onChange,
  errors,
  disabled,
}: {
  rules: readonly RuleRow[];
  onChange: (rules: RuleRow[]) => void;
  errors: ReadonlyMap<string, string>;
  disabled: boolean;
}) {
  const set = (id: number, patch: Partial<RuleRow>): void => {
    onChange(rules.map((r) => (r.id === id ? { ...r, ...patch } : r)));
  };
  const listError = errors.get('/rules');
  return (
    <fieldset className="flex min-w-0 flex-col gap-2">
      <legend className="mb-1 text-sm font-medium text-fg-2">Rules</legend>
      {rules.map((rule, i) => {
        const error = rowError(errors, `/rules/${String(i)}`);
        return (
          <div key={rule.id} className="flex min-w-0 flex-col gap-1">
            <div
              role="group"
              aria-label={`Rule ${String(i + 1)}`}
              className="flex items-center gap-2"
            >
              <Choice
                label={`Rule ${String(i + 1)} field`}
                value={rule.field}
                options={RULE_FIELDS}
                disabled={disabled}
                invalid={error !== undefined}
                className="w-36 shrink-0"
                onChange={(field) => {
                  set(rule.id, { field });
                }}
              />
              <Choice
                label={`Rule ${String(i + 1)} operator`}
                value={rule.op}
                options={OPERATORS}
                disabled={disabled}
                className="w-40 shrink-0"
                onChange={(op) => {
                  set(rule.id, { op });
                }}
              />
              <Input
                aria-label={`Rule ${String(i + 1)} value`}
                aria-invalid={error !== undefined || undefined}
                value={rule.value}
                disabled={disabled}
                placeholder={rule.field === 'path' ? '/pricing' : 'value'}
                className="min-w-0 flex-1"
                onChange={(event) => {
                  set(rule.id, { value: event.target.value });
                }}
              />
              {disabled ? null : (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label={`Remove rule ${String(i + 1)}`}
                  disabled={rules.length <= 1}
                  onClick={() => {
                    onChange(rules.filter((r) => r.id !== rule.id));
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
      {listError ? <p className="text-xs text-bad-ink">{listError}</p> : null}
      {disabled ? null : (
        <div>
          <Button
            type="button"
            size="sm"
            disabled={rules.length >= MAX_RULES}
            onClick={() => {
              onChange([...rules, blankRule()]);
            }}
          >
            <Icon icon={Plus} size={14} />
            Add rule
          </Button>
        </div>
      )}
    </fieldset>
  );
}
