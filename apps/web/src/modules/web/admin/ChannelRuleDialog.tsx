import type {
  ChannelOp,
  ChannelPredicate,
  ChannelRule,
  SignalField,
} from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
} from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { useId, useState } from 'react';
import { Choice, Field } from '../components/parts';
import { FALLBACK, FIELDS, NAME_PATTERN, OPS, needsValues } from './channels';
import { newRowId } from './editors';

interface PredRow {
  id: number;
  field: SignalField;
  op: ChannelOp;
  values: string[];
  draft: string;
}
interface GroupRow {
  id: number;
  preds: PredRow[];
}

const blankPred = (): PredRow => ({
  id: newRowId(),
  field: 'utm_medium',
  op: 'in',
  values: [],
  draft: '',
});

const toRows = (rule: ChannelRule | undefined): GroupRow[] =>
  rule
    ? rule.when.map((g) => ({
        id: newRowId(),
        preds: g.map((p) => ({
          id: newRowId(),
          field: p.field,
          op: p.op,
          values: [...(p.values ?? [])],
          draft: '',
        })),
      }))
    : [{ id: newRowId(), preds: [blankPred()] }];

/** Values are lower-case `[a-z0-9._-]` (the server's rule). */
const VALUE = /^[a-z0-9._-]{1,100}$/;

function Tags({
  label,
  row,
  onChange,
}: {
  label: string;
  row: PredRow;
  onChange: (patch: Partial<PredRow>) => void;
}) {
  const commit = (): void => {
    const parts = row.draft
      .split(/[,\s]+/)
      .map((p) => p.trim().toLowerCase())
      .filter((p) => p !== '' && !row.values.includes(p));
    if (parts.length > 0) onChange({ values: [...row.values, ...parts], draft: '' });
    else onChange({ draft: '' });
  };
  return (
    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 rounded-sm border border-line-2 bg-surface px-1.5 py-1">
      {row.values.map((v) => (
        <span
          key={v}
          className="inline-flex h-5 items-center gap-1 rounded-sm bg-sunken px-1.5 font-mono text-[11px]"
        >
          {v}
          <button
            type="button"
            aria-label={`Remove ${v} from ${label}`}
            className="cursor-pointer text-fg-3 hover:text-fg"
            onClick={() => {
              onChange({ values: row.values.filter((x) => x !== v) });
            }}
          >
            <Icon icon={X} size={10} />
          </button>
        </span>
      ))}
      <input
        aria-label={`${label} values`}
        className="min-w-24 flex-1 bg-transparent px-1 font-mono text-[12px] outline-none"
        placeholder="Add a value, press Enter"
        value={row.draft}
        onChange={(e) => {
          onChange({ draft: e.target.value });
        }}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ',') {
            e.preventDefault();
            commit();
          }
        }}
      />
    </div>
  );
}

function RuleForm({
  rule,
  taken,
  onSave,
  onClose,
}: {
  rule: ChannelRule | undefined;
  /** The other rules' channel names (lower-cased): a name is used once. */
  taken: readonly string[];
  onSave: (rule: ChannelRule) => void;
  onClose: () => void;
}) {
  const id = useId();
  const [channel, setChannel] = useState(rule?.channel ?? '');
  const [groups, setGroups] = useState<GroupRow[]>(() => toRows(rule));
  const [error, setError] = useState<string>();
  const [nameError, setNameError] = useState<string>();

  const setPred = (gid: number, pid: number, patch: Partial<PredRow>): void => {
    setGroups(
      groups.map((g) =>
        g.id === gid
          ? { ...g, preds: g.preds.map((p) => (p.id === pid ? { ...p, ...patch } : p)) }
          : g,
      ),
    );
  };

  const submit = (): void => {
    const name = channel.trim();
    setNameError(undefined);
    setError(undefined);
    if (!NAME_PATTERN.test(name)) {
      setNameError('Use 1 to 40 letters, digits, spaces or & / + -.');
      return;
    }
    if (name.toLowerCase() === FALLBACK.toLowerCase()) {
      setNameError(`${FALLBACK} is the channel for everything else.`);
      return;
    }
    if (taken.includes(name.toLowerCase())) {
      setNameError('Another rule already uses this name.');
      return;
    }
    const when: ChannelPredicate[][] = [];
    for (const g of groups) {
      const preds: ChannelPredicate[] = [];
      for (const p of g.preds) {
        // A value typed but not committed still counts.
        const pending = p.draft
          .split(/[,\s]+/)
          .map((v) => v.trim().toLowerCase())
          .filter((v) => v !== '');
        const values = [...new Set([...p.values, ...pending])];
        if (needsValues(p.op)) {
          if (values.length === 0) {
            setError('Every condition needs at least one value.');
            return;
          }
          if (values.some((v) => !VALUE.test(v))) {
            setError('Values use lower-case letters, digits, dots, dashes and underscores.');
            return;
          }
          preds.push({ field: p.field, op: p.op, values });
        } else preds.push({ field: p.field, op: p.op });
      }
      if (preds.length === 0) {
        setError('Remove the empty group or add a condition.');
        return;
      }
      when.push(preds);
    }
    if (when.length === 0) {
      setError('Add at least one condition.');
      return;
    }
    onSave({ channel: name, when });
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">{rule ? 'Edit rule' : 'Add rule'}</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          A session joins the channel when any group holds; a group holds when all its conditions
          do.
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        <Field label="Channel" id={`${id}-name`} error={nameError}>
          <Input
            id={`${id}-name`}
            value={channel}
            aria-invalid={nameError !== undefined || undefined}
            placeholder="Paid Search"
            onChange={(e) => {
              setChannel(e.target.value);
            }}
          />
        </Field>
        {groups.map((g, gi) => (
          <fieldset
            key={g.id}
            className="flex min-w-0 flex-col gap-2 rounded-md border border-line p-2.5"
          >
            <legend className="px-1 text-sm font-medium text-fg-2">
              {gi === 0 ? 'When' : 'Or when'}
            </legend>
            {g.preds.map((p, pi) => {
              const name = `Group ${String(gi + 1)} condition ${String(pi + 1)}`;
              return (
                <div key={p.id} role="group" aria-label={name} className="flex flex-wrap gap-2">
                  <Choice
                    label={`${name} field`}
                    value={p.field}
                    options={FIELDS}
                    className="w-40 shrink-0"
                    onChange={(field) => {
                      setPred(g.id, p.id, { field });
                    }}
                  />
                  <Choice
                    label={`${name} operator`}
                    value={p.op}
                    options={OPS}
                    className="w-44 shrink-0"
                    onChange={(op) => {
                      setPred(g.id, p.id, { op });
                    }}
                  />
                  {needsValues(p.op) ? (
                    <Tags
                      label={name}
                      row={p}
                      onChange={(patch) => {
                        setPred(g.id, p.id, patch);
                      }}
                    />
                  ) : (
                    <span className="flex-1" />
                  )}
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`Remove ${name.toLowerCase()}`}
                    onClick={() => {
                      setGroups(
                        groups
                          .map((x) =>
                            x.id === g.id
                              ? { ...x, preds: x.preds.filter((y) => y.id !== p.id) }
                              : x,
                          )
                          .filter((x) => x.preds.length > 0),
                      );
                    }}
                  >
                    <Icon icon={X} size={14} />
                  </Button>
                </div>
              );
            })}
            <div>
              <Button
                type="button"
                size="sm"
                onClick={() => {
                  setGroups(
                    groups.map((x) =>
                      x.id === g.id ? { ...x, preds: [...x.preds, blankPred()] } : x,
                    ),
                  );
                }}
              >
                <Icon icon={Plus} size={14} />
                Add condition
              </Button>
            </div>
          </fieldset>
        ))}
        <div>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              setGroups([...groups, { id: newRowId(), preds: [blankPred()] }]);
            }}
          >
            <Icon icon={Plus} size={14} />
            Add group
          </Button>
        </div>
        {error ? (
          <p role="alert" className="text-sm text-bad-ink">
            {error}
          </p>
        ) : null}
      </DialogBody>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" variant="primary">
          {rule ? 'Save rule' : 'Add rule'}
        </Button>
      </DialogFooter>
    </form>
  );
}

export function ChannelRuleDialog({
  open,
  rule,
  taken,
  onSave,
  onClose,
}: {
  open: boolean;
  rule: ChannelRule | undefined;
  taken: readonly string[];
  onSave: (rule: ChannelRule) => void;
  onClose: () => void;
}) {
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <RuleForm rule={rule} taken={taken} onSave={onSave} onClose={onClose} />
      </DialogContent>
    </Dialog>
  );
}
