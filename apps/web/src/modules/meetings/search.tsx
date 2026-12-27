import { Fragment, type ReactNode } from 'react';
import type { HighlightRange, SearchRowProps } from '@/shell/sdk';
import { MeetingChipIcon } from './components/ChipIcon';
import { anchorSeconds, fmtOffset } from './format';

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
 * A meeting in the palette and on /search: the glyph, the title with the match marked and the key.
 * A hit with a moment (its anchor is `M-41@00:02:10`: a transcript window, a chapter or a decision)
 * shows the moment and the line, as the mockup's Calls list does; the shell opens the page at
 * `?t=` from the same anchor. For a transcript window the subtitle is the speaker; for a chapter
 * or a decision it is the meeting.
 */
export default function MeetingSearchRow({ item }: SearchRowProps) {
  const seconds = anchorSeconds(item.anchor);
  const line = item.snippet ?? '';
  return (
    <>
      <MeetingChipIcon status={item.chip.status} />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">
          <Highlighted text={item.title} ranges={item.highlights.title} />
        </span>
        {seconds !== undefined ? (
          <span className="truncate text-xs text-fg-3">
            <span className="font-mono">{fmtOffset(seconds * 1000)}</span>{' '}
            {item.subtitle ? (
              <span>
                {item.subtitle}
                {line ? ': ' : ''}
              </span>
            ) : null}
            <Highlighted text={line} ranges={item.highlights.snippet} />
          </span>
        ) : item.subtitle ? (
          <span className="truncate text-xs text-fg-3">{item.subtitle}</span>
        ) : null}
      </span>
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
    </>
  );
}
