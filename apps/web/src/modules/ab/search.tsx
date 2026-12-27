import { Fragment, type ReactNode } from 'react';
import type { HighlightRange, SearchRowProps } from '@/shell/sdk';
import { ExperimentChipIcon, FlagChipIcon } from './components/ChipIcon';

const STATUS_LABEL: Record<string, string> = {
  draft: 'Draft',
  review: 'In review',
  running: 'Running',
  stopped: 'Stopped',
  decided: 'Decided',
  archived: 'Archived',
  active: 'Active',
  killed: 'Kill switch on',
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
 * An experiment or a flag in the palette and on /search: the glyph toned by the status, the name
 * with the match marked, the subtitle the search shell gives, the status in words and the key.
 * It reads the item only.
 */
export default function AbSearchRow({ item }: SearchRowProps) {
  const status = item.chip.status;
  const label = status === null ? undefined : STATUS_LABEL[status];
  const Glyph = item.kind === 'flag' ? FlagChipIcon : ExperimentChipIcon;
  return (
    <>
      <Glyph status={status} />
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
