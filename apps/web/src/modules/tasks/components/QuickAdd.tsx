import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { Button, Input } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useLayoutEffect, useRef, useState } from 'react';
import { useWriteState } from '@/shell/sdk';
import { createTask } from '../api';
import type { NewTaskPrefill } from '../hooks/task-search';

export function QuickAdd({
  label,
  prefill,
  onClose,
}: {
  label: string;
  prefill: NewTaskPrefill;
  onClose?: () => void;
}) {
  const [title, setTitle] = useState('');
  const input = useRef<HTMLInputElement>(null);
  const id = useId();
  const state = useWriteState();
  useLayoutEffect(() => {
    input.current?.focus();
  }, []);
  const create = useMutation({
    mutationFn: ({ title: value, key }: { title: string; key: string }) =>
      createTask({ ...prefill, title: value }, key),
    onSuccess: (_task, variables) => {
      setTitle((current) => (current.trim() === variables.title ? '' : current));
      input.current?.focus();
    },
  });
  return (
    <form
      className="space-y-1 px-6 py-2"
      onKeyDownCapture={(event) => {
        if (event.key === 'Escape' && onClose) {
          event.preventDefault();
          event.stopPropagation();
          onClose();
        }
      }}
      onSubmit={(event) => {
        event.preventDefault();
        if (!title.trim() || create.isPending || state.disabled) return;
        create.mutate({ title: title.trim(), key: newIdempotencyKey() });
      }}
    >
      <div className="flex items-center gap-2">
        <label htmlFor={id} className="sr-only">
          Quick add in {label}
        </label>
        <Input
          ref={input}
          id={id}
          value={title}
          maxLength={255}
          placeholder="+ Add task…"
          disabled={state.disabled}
          title={state.label ?? undefined}
          onChange={(e) => {
            setTitle(e.target.value);
          }}
          aria-describedby={create.error ? `${id}-error` : undefined}
        />
        <Button
          type="submit"
          size="sm"
          variant="ghost"
          disabled={state.disabled || create.isPending || !title.trim()}
        >
          {create.isPending ? 'Adding…' : 'Add task'}
        </Button>
      </div>
      {state.label && <p className="text-sm text-fg-2">{state.label}</p>}
      {create.error && (
        <p id={`${id}-error`} role="alert" className="text-sm text-bad-ink">
          {toApiError(create.error).problem?.errors?.[0]?.message ?? create.error.message}
        </p>
      )}
      {create.error && toApiError(create.error).retryable && (
        <Button
          size="sm"
          disabled={state.disabled}
          onClick={() => {
            if (!state.disabled) create.mutate(create.variables);
          }}
        >
          Retry adding task
        </Button>
      )}
    </form>
  );
}
