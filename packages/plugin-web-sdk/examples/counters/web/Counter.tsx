import { guardedMutationFn, invalidateQueries, useWriteState } from '@wrapt/plugin-web-sdk';
import { listKey } from '@wrapt/plugin-web-sdk/api';
import { Button } from '@wrapt/plugin-web-sdk/ui';
import { useMutation } from '@tanstack/react-query';
import { MODULE, raise, type Counter } from './api';

/** One counter: its number, in the tile that only this plugin has a style for, and "Add one". */
export function CounterRow({ counter }: { counter: Counter }) {
  const write = useWriteState();
  const add = useMutation({
    mutationFn: guardedMutationFn(() => raise(counter.key)),
    onSuccess: () => invalidateQueries({ queryKey: listKey(MODULE, 'counters') }),
  });
  return (
    <li className="group flex items-center gap-3 px-3 py-2 sm:px-5">
      <span className="counters-tile bg-accent-soft font-mono text-accent-ink tabular-nums">
        {counter.value}
      </span>
      <span className="min-w-0 grow truncate text-md">{counter.title}</span>
      <span className="font-mono text-sm text-fg-3 group-hover:text-fg">{counter.key}</span>
      <Button
        size="sm"
        className="rounded-[13px]"
        aria-label={`Add one to ${counter.title}`}
        disabled={write.disabled || add.isPending}
        onClick={() => {
          add.mutate();
        }}
      >
        +1
      </Button>
    </li>
  );
}
