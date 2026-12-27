import { Fragment, type ReactNode } from 'react';
import type { HighlightRange, SearchRowProps } from '@/shell/sdk';
import { TaskStatusIcon } from './components/TaskStatus';
import { STATUSES } from './model/status';

function Highlighted({ text, ranges }: { text: string; ranges: readonly HighlightRange[] }) {
  const parts: ReactNode[] = [];
  let at = 0;
  ranges.forEach(([start, end], index) => {
    const from = Math.max(start, at);
    const to = Math.min(end, text.length);
    if (to <= from) return;
    if (from > at)
      parts.push(<Fragment key={`t${String(index)}`}>{text.slice(at, from)}</Fragment>);
    parts.push(
      <mark key={`m${String(index)}`} className="bg-transparent font-semibold text-fg">
        {text.slice(from, to)}
      </mark>,
    );
    at = to;
  });
  if (at < text.length) parts.push(<Fragment key="end">{text.slice(at)}</Fragment>);
  return <>{parts}</>;
}

export default function TaskSearchRow({ item }: SearchRowProps) {
  const status = STATUSES.find((value) => value === item.chip.status) ?? 'todo';
  return (
    <>
      <TaskStatusIcon status={status} />
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
      <span className="min-w-0 flex-1 truncate">
        <Highlighted text={item.title} ranges={item.highlights.title} />
      </span>
    </>
  );
}
