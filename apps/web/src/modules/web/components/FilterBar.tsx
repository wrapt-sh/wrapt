import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  Kbd,
} from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { useState } from 'react';
import { Choice } from './parts';
import { FILTER_FIELDS, FILTER_OPS, MAX_FILTERS, filterWords, parseFilter } from '../report';

/** The chips of the active filters (PRD-06 section 6) and the button that opens the picker. */
export function FilterBar({
  filters,
  compare,
  onRemove,
  onAdd,
  onToggleCompare,
}: {
  filters: readonly string[];
  compare: 'previous' | 'none';
  onRemove: (item: string) => void;
  onAdd: () => void;
  onToggleCompare: () => void;
}) {
  return (
    <div className="flex flex-wrap items-center gap-1.5 text-sm" aria-label="Filters" role="group">
      {filters.map((item) => (
        <span
          key={item}
          className="inline-flex h-6 items-center gap-1 rounded-sm border border-line-2 bg-surface pr-0.5 pl-2 text-fg"
        >
          <span>{filterWords(item)}</span>
          <button
            type="button"
            aria-label={`Remove filter ${filterWords(item)}`}
            className="inline-flex size-5 cursor-pointer items-center justify-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
            onClick={() => {
              onRemove(item);
            }}
          >
            <Icon icon={X} size={12} />
          </button>
        </span>
      ))}
      <Button size="sm" variant="ghost" disabled={filters.length >= MAX_FILTERS} onClick={onAdd}>
        <Icon icon={Plus} size={14} />
        Add filter
        <Kbd>/</Kbd>
      </Button>
      <span className="flex-1" />
      <Button size="sm" variant="ghost" onClick={onToggleCompare}>
        {compare === 'previous' ? 'Compare: previous period' : 'Compare: off'}
      </Button>
    </div>
  );
}

/** The picker: a field, an operator and a value; it returns `field:op:value`. */
export function FilterPicker({
  open,
  onClose,
  onAdd,
}: {
  open: boolean;
  onClose: () => void;
  onAdd: (item: string) => void;
}) {
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>{open ? <PickerForm onClose={onClose} onAdd={onAdd} /> : null}</DialogContent>
    </Dialog>
  );
}

function PickerForm({ onClose, onAdd }: { onClose: () => void; onAdd: (item: string) => void }) {
  const [field, setField] = useState<string>('country');
  const [op, setOp] = useState<string>('eq');
  const [value, setValue] = useState('');
  const ready = value.trim() !== '';
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!ready) return;
        onAdd(`${field}:${op}:${value.trim()}`);
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">Add filter</DialogTitle>
      </DialogHeader>
      <DialogBody>
        <div className="flex flex-col gap-3">
          <Choice label="Field" value={field} options={FILTER_FIELDS} onChange={setField} />
          <Choice label="Operator" value={op} options={FILTER_OPS} onChange={setOp} />
          <Input
            aria-label="Value"
            placeholder={op === 'in' || op === 'not_in' ? 'DE,NL' : 'Value'}
            value={value}
            onChange={(event) => {
              setValue(event.target.value);
            }}
          />
        </div>
      </DialogBody>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" disabled={!ready}>
          Add filter
        </Button>
      </DialogFooter>
    </form>
  );
}

export { parseFilter };
