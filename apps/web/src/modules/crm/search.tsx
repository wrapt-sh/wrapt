import { Icon } from '@wrapt/ui';
import { User } from 'lucide-react';
import { Fragment, type ReactNode } from 'react';
import type { HighlightRange, SearchRowProps } from '@/shell/sdk';

import { StageGlyph } from './components/StageGlyph';

// P5: the search rows of the `company`, `person` and `deal` kinds (one component serves all three),
// as the Tasks row: the glyph, the name with the match marked, the subtitle, the key.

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

function Glyph({ kind, stage }: { kind: string; stage: string | null }) {
  return kind === 'person' ? (
    <Icon icon={User} size={12} aria-hidden />
  ) : (
    <StageGlyph stage={stage} />
  );
}

export default function CrmSearchRow({ item }: SearchRowProps) {
  return (
    <>
      <Glyph kind={item.kind} stage={item.chip.status} />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">
          <Highlighted text={item.title} ranges={item.highlights.title} />
        </span>
        {item.subtitle ? <span className="truncate text-xs text-fg-3">{item.subtitle}</span> : null}
      </span>
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
    </>
  );
}
