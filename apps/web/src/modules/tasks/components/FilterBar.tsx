import { Button, Icon, Input } from '@wrapt/ui';
import { Search } from 'lucide-react';
import { useEffect, useId, useImperativeHandle, useRef, useState, type Ref } from 'react';
import { fromChips, toChips, removeChip } from '../query/chips';
import { parse, print } from '../query/dsl';

export function FilterBar({
  value,
  onChange,
  inputRef,
  savedConditions = false,
}: {
  value: string;
  onChange: (value: string) => void;
  inputRef?: Ref<HTMLInputElement> | undefined;
  savedConditions?: boolean;
}) {
  const [draft, setDraft] = useState(value);
  const [source, setSource] = useState(value);
  const [editing, setEditing] = useState<string>();
  const [editValue, setEditValue] = useState('');
  const [focused, setFocused] = useState(false);
  const [panelOpen, setPanelOpen] = useState(false);
  const mainInput = useRef<HTMLInputElement>(null);
  useImperativeHandle(inputRef, () => {
    if (!mainInput.current) throw new Error('Task filter input is not mounted');
    return mainInput.current;
  });
  const editInput = useRef<HTMLInputElement>(null);
  const id = useId();
  if (source !== value) {
    setSource(value);
    setDraft(value);
  }
  const parsed = parse(draft);
  const valid = 'error' in parsed ? parse(value) : parsed;
  const chips = 'error' in valid ? [] : toChips(valid);
  useEffect(() => {
    if (draft === value || 'error' in parse(draft)) return;
    const timer = setTimeout(() => {
      onChange(draft);
    }, 250);
    return () => {
      clearTimeout(timer);
    };
  }, [draft, value, onChange]);
  useEffect(() => {
    if (editing) editInput.current?.focus();
  }, [editing]);
  const commit = (text: string) => {
    setDraft(text);
  };
  return (
    <div
      role="group"
      aria-label="Task filter"
      data-task-filter=""
      data-expanded={focused || draft.length > 0}
      className="relative w-[200px] max-w-[360px] shrink-0 data-[expanded=true]:w-[min(360px,calc(100vw-32px))]"
      onFocus={() => {
        setFocused(true);
        setPanelOpen(true);
      }}
      onBlur={(event) => {
        if (event.currentTarget.contains(event.relatedTarget)) return;
        setFocused(false);
        setPanelOpen(false);
      }}
      onKeyDownCapture={(event) => {
        if (event.key !== 'Escape' || !panelOpen) return;
        event.preventDefault();
        event.stopPropagation();
        mainInput.current?.focus();
        setEditing(undefined);
        setPanelOpen(false);
      }}
    >
      <label className="sr-only" htmlFor={id}>
        Filter tasks
      </label>
      <Icon icon={Search} className="pointer-events-none absolute top-1.5 left-2.25 text-fg-3" />
      <Input
        ref={mainInput}
        id={id}
        value={draft}
        placeholder="Filter tasks"
        className="h-control pl-7.5"
        aria-invalid={'error' in parsed}
        aria-describedby={'error' in parsed ? `${id}-error` : undefined}
        onChange={(event) => {
          commit(event.target.value);
        }}
      />
      {('error' in parsed || chips.length > 0 || savedConditions) && (
        <div
          role="region"
          aria-label="Filter conditions"
          hidden={!panelOpen}
          className="absolute top-full right-0 z-(--z-popover) mt-1 w-full min-w-[200px] space-y-2 rounded-md border border-line-2 bg-surface p-2 shadow-md"
        >
          {'error' in parsed && (
            <p id={`${id}-error`} role="status" aria-live="polite" className="text-sm text-bad-ink">
              {parsed.error} at position {parsed.position}
            </p>
          )}
          {(chips.length > 0 || savedConditions) && (
            <div role="group" aria-label="Active filters" className="flex flex-wrap gap-1.5">
              {savedConditions && (
                <span className="inline-flex items-center rounded-sm border border-line-control bg-sunken px-2 text-sm">
                  Saved conditions
                </span>
              )}
              {chips.map((chip) => (
                <div
                  key={chip.id}
                  className="inline-flex items-center rounded-sm border border-line-control bg-sunken text-sm"
                >
                  {editing === chip.id ? (
                    <form
                      className="flex items-center gap-1"
                      onSubmit={(event) => {
                        event.preventDefault();
                        const query = parse(editValue);
                        if ('error' in query) return;
                        const replacements = toChips(query);
                        const next = chips.flatMap((c) => (c.id === chip.id ? replacements : [c]));
                        commit(print(fromChips(next)) ?? '');
                        mainInput.current?.focus();
                        setEditing(undefined);
                      }}
                    >
                      <Input
                        ref={editInput}
                        aria-label="Edit filter"
                        value={editValue}
                        onChange={(event) => {
                          setEditValue(event.target.value);
                        }}
                      />
                      <Button size="sm" type="submit">
                        Apply
                      </Button>
                      <Button
                        size="sm"
                        onClick={() => {
                          mainInput.current?.focus();
                          setEditing(undefined);
                        }}
                      >
                        Cancel
                      </Button>
                    </form>
                  ) : (
                    <>
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={!chip.editable}
                        aria-label={`Edit ${chip.label}`}
                        onClick={() => {
                          setEditing(chip.id);
                          setEditValue(
                            chip.text === undefined
                              ? chip.label
                              : (print({ filter: null, text: chip.text }) ?? chip.label),
                          );
                        }}
                      >
                        {chip.label}
                      </Button>
                      {chip.editable && (
                        <Button
                          size="sm"
                          variant="ghost"
                          aria-label={`Remove ${chip.label}`}
                          onClick={() => {
                            mainInput.current?.focus();
                            commit(print(fromChips(removeChip(chips, chip.id))) ?? '');
                          }}
                        >
                          ×
                        </Button>
                      )}
                    </>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
