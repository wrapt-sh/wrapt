import { Button, Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { taskListQuery } from '../api';
import type { TaskSummary } from '../types';

export function ParentTaskPicker({
  value,
  onChange,
  exclude,
  error,
  label = 'Parent',
  allowClear = true,
}: {
  value: string | null;
  onChange: (ref: string | null, task?: TaskSummary) => void;
  exclude?: string | undefined;
  error?: string | undefined;
  label?: string;
  allowClear?: boolean;
}) {
  const [text, setText] = useState('');
  const id = useId();
  const query = useQuery(taskListQuery({ text, limit: 20, completed_window: 'all' }));
  const rows =
    query.data && 'items' in query.data ? query.data.items.filter((t) => t.key !== exclude) : [];
  return (
    <fieldset className="space-y-2">
      <legend className="mb-2 text-sm font-medium text-fg-2">
        {label}
        {value ? ` · ${value}` : ''}
      </legend>
      <Input
        id={id}
        aria-label={label === 'Parent' ? 'Find parent task' : 'Find task'}
        placeholder="Search tasks…"
        value={text}
        aria-invalid={Boolean(error)}
        aria-describedby={error ? `${id}-error` : undefined}
        onChange={(e) => {
          setText(e.target.value);
        }}
      />
      <div
        className="max-h-36 space-y-1 overflow-y-auto"
        role="group"
        aria-label={label === 'Parent' ? 'Parent tasks' : 'Matching tasks'}
      >
        {allowClear && (
          <Button
            size="sm"
            variant={value === null ? 'default' : 'ghost'}
            aria-pressed={value === null}
            onClick={() => {
              onChange(null);
            }}
          >
            No parent
          </Button>
        )}
        {rows.map((task) => (
          <Button
            key={task.key}
            size="sm"
            variant={value === task.key ? 'default' : 'ghost'}
            className="flex w-full justify-start"
            aria-pressed={value === task.key}
            onClick={() => {
              onChange(task.key, task);
            }}
          >
            <span className="font-mono text-sm text-fg-2">{task.key}</span> {task.title}
          </Button>
        ))}
      </div>
      {query.isPending && (
        <p role="status" className="text-sm text-fg-2">
          Finding tasks…
        </p>
      )}
      {query.error && (
        <p role="alert" className="text-sm text-bad-ink">
          {query.error.message}
        </p>
      )}
      {query.isSuccess && rows.length === 0 && (
        <p role="status" className="text-sm text-fg-2">
          No matching tasks
        </p>
      )}
      {error && (
        <p id={`${id}-error`} role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      )}
    </fieldset>
  );
}
