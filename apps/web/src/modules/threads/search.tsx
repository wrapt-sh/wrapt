import { Fragment, type ReactNode } from 'react';
import type { HighlightRange, SearchRowProps } from '@/shell/sdk';
import { StatusPill } from './components/StatusPill';
import { statusPill } from './format';
import { ThreadStatusGlyph } from './ThreadChipGlyph';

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

/** A thread in the palette and on /search: the glyph, title, key, status pill and agent. */
export default function ThreadSearchRow({ item }: SearchRowProps) {
  const pill = statusPill(item.chip.status);
  return (
    <>
      <ThreadStatusGlyph status={item.chip.status} />
      <span className="min-w-0 flex-1 truncate">
        <Highlighted text={item.title} ranges={item.highlights.title} />
      </span>
      {item.subtitle ? <span className="shrink-0 text-sm text-fg-2">{item.subtitle}</span> : null}
      {pill ? <StatusPill thread={{ pill }} /> : null}
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
    </>
  );
}
