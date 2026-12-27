import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  buttonVariants,
} from '@wrapt/ui';
import { X } from 'lucide-react';
import { useId, useState } from 'react';
import {
  FILTER_OPS,
  MAX_FILTERS,
  filterLabel,
  takesList,
  takesNoValue,
  toFilterText,
} from '../filters';
import type { Dimension, QueryFilter } from '../types';
import { Choice, Field } from './insight-parts';

/** The Metrics view bar's "Filter" button (PA-FR-26) and the dialog it opens. */
export function FilterButton({
  dimensions,
  count,
  onAdd,
}: {
  dimensions: readonly Dimension[];
  count: number;
  onAdd: (filter: QueryFilter) => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        disabled={count >= MAX_FILTERS}
        onClick={() => {
          setOpen(true);
        }}
        className={buttonVariants({ size: 'sm' })}
      >
        Filter
      </button>
      {open ? (
        <FilterDialog
          dimensions={dimensions}
          onClose={() => {
            setOpen(false);
          }}
          onAdd={(f) => {
            setOpen(false);
            onAdd(f);
          }}
        />
      ) : null}
    </>
  );
}

function FilterDialog({
  dimensions,
  onClose,
  onAdd,
}: {
  dimensions: readonly Dimension[];
  onClose: () => void;
  onAdd: (filter: QueryFilter) => void;
}) {
  const id = useId();
  const [field, setField] = useState(dimensions[0]?.name ?? '');
  const [op, setOp] = useState<QueryFilter['op']>('eq');
  const [value, setValue] = useState('');
  const needsValue = !takesNoValue(op);
  const parts = value
    .split(',')
    .map((v) => v.trim())
    .filter((v) => v !== '');
  const ready = field !== '' && (!needsValue || (takesList(op) ? parts.length > 0 : value !== ''));
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle className="text-[16px]">Add filter</DialogTitle>
          <DialogDescription className="text-sm text-fg-3">
            Narrows the metric to events with this property.
          </DialogDescription>
        </DialogHeader>
        <form
          className="grid gap-3 px-4 pb-4"
          onSubmit={(e) => {
            e.preventDefault();
            if (!ready) return;
            onAdd({
              field,
              op,
              ...(needsValue ? { value: takesList(op) ? parts : value } : {}),
            });
          }}
        >
          <Field label="Field" id={`${id}-field`}>
            <Choice
              label="Field"
              value={field}
              options={dimensions.map((d) => ({ value: d.name, label: d.name }))}
              onChange={setField}
            />
          </Field>
          <Field label="Condition" id={`${id}-op`}>
            <Choice<QueryFilter['op']>
              label="Condition"
              value={op}
              options={FILTER_OPS}
              onChange={setOp}
            />
          </Field>
          {needsValue ? (
            <Field
              label="Value"
              id={`${id}-value`}
              hint={takesList(op) ? 'Separate the values with commas.' : ''}
            >
              <Input
                id={`${id}-value`}
                value={value}
                onChange={(e) => {
                  setValue(e.target.value);
                }}
              />
            </Field>
          ) : null}
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={!ready}>
              Add filter
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/** The filters of the view as chips with a remove button each. */
export function FilterChips({
  filters,
  onRemove,
}: {
  filters: readonly QueryFilter[];
  onRemove: (text: string) => void;
}) {
  if (filters.length === 0) return null;
  return (
    <ul aria-label="Filters" className="m-0 flex list-none flex-wrap items-center gap-1.5 p-0 pb-3">
      {filters.map((f) => {
        const text = toFilterText(f);
        return (
          <li
            key={text}
            className="inline-flex items-center gap-1 rounded-full border border-line bg-surface py-0.5 pr-1 pl-2.5 text-[12px] text-fg-2"
          >
            {filterLabel(f)}
            <button
              type="button"
              aria-label={`Remove filter ${filterLabel(f)}`}
              onClick={() => {
                onRemove(text);
              }}
              className="inline-flex size-4 cursor-pointer items-center justify-center rounded-full text-fg-3 hover:bg-hover hover:text-fg"
            >
              <Icon icon={X} size={12} />
            </button>
          </li>
        );
      })}
    </ul>
  );
}
