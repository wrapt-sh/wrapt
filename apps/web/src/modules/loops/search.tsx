import { Fragment, type ReactNode } from 'react';
import type { HighlightRange, SearchRowProps } from '@/shell/sdk';
import { LoopChipIcon } from './components/ChipIcon';

const STATUS_LABEL: Record<string, string> = {
  draft: 'Draft',
  active: 'Active',
  paused: 'Paused',
  archived: 'Archived',
};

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

/**
 * A loop in the palette and on /search (D13): the status glyph, the name with the match marked,
 * the subtitle the search shell gives (its trigger), the status in words and the key. It reads the
 * item only; runs are not searchable.
 */
export default function LoopSearchRow({ item }: SearchRowProps) {
  const status = item.chip.status;
  const label = status === null ? undefined : STATUS_LABEL[status];
  return (
    <>
      <LoopChipIcon status={status} />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">
          <Highlighted text={item.title} ranges={item.highlights.title} />
        </span>
        {item.subtitle ? <span className="truncate text-xs text-fg-3">{item.subtitle}</span> : null}
      </span>
      {label ? <span className="shrink-0 text-xs text-fg-2">{label}</span> : null}
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
    </>
  );
}
