import type { SearchRowProps } from '@/shell/sdk';

/**
 * A fixture `search.task` row (plan 4.10), to test `SearchRowProps`: the module draws the whole
 * option content, with the task's status as a badge. Metadata is `--fg-2`, never `--fg-3` (the
 * highlighted row's background would fail contrast).
 */
export function TaskSearchRow({ item }: SearchRowProps) {
  return (
    <span data-testid="task-search-row" className="flex min-w-0 flex-1 items-center gap-2">
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
      <span className="min-w-0 flex-1 truncate">{item.title}</span>
      {item.chip.status ? (
        <span className="shrink-0 rounded-sm border border-line-2 px-1.5 text-xs text-fg-2">
          {item.chip.status}
        </span>
      ) : null}
    </span>
  );
}
