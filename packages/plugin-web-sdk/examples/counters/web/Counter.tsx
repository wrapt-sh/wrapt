import { guardedMutationFn, useWriteState } from '@wrapt/plugin-web-sdk';
import { Button } from '@wrapt/plugin-web-sdk/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { addTo, countersQuery, type Counter, type CounterList } from './api';

/** One counter: its number, in the tile that only this plugin has a style for, and "Add one". */
export function CounterRow({ counter }: { counter: Counter }) {
  const write = useWriteState();
  const queryClient = useQueryClient();
  const add = useMutation({
    mutationFn: guardedMutationFn(() => addTo(counter.key, 1)),
    // The server has taken it and adds in a moment, so its list is still the old one.
    onSuccess: () => {
      queryClient.setQueryData<CounterList>(
        countersQuery().queryKey,
        (old) =>
          old && {
            items: old.items.map((c) => (c.key === counter.key ? { ...c, value: c.value + 1 } : c)),
          },
      );
    },
  });
  return (
    <li className="group flex items-center gap-3 px-3 py-2 sm:px-5">
      <span className="counters-tile bg-accent-soft font-mono text-accent-ink tabular-nums">
        {counter.value}
      </span>
      <span className="min-w-0 grow truncate text-md">{counter.name}</span>
      <span className="font-mono text-sm text-fg-3 group-hover:text-fg">{counter.key}</span>
      <Button
        size="sm"
        className="rounded-[13px]"
        aria-label={`Add one to ${counter.name}`}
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
