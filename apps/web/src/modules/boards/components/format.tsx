import { Fragment } from 'react';
import type { HighlightRange } from '@/shell/sdk';

/** `text` with `<mark>` around the `[start, end)` ranges. */
export function Highlighted({ text, ranges }: { text: string; ranges: readonly HighlightRange[] }) {
  const parts: React.ReactNode[] = [];
  let at = 0;
  ranges.forEach(([start, end], i) => {
    const from = Math.max(start, at);
    const to = Math.min(end, text.length);
    if (to <= from) return;
    if (from > at) parts.push(<Fragment key={`t${i.toString()}`}>{text.slice(at, from)}</Fragment>);
    parts.push(
      <mark key={`m${i.toString()}`} className="bg-transparent font-semibold text-fg">
        {text.slice(from, to)}
      </mark>,
    );
    at = to;
  });
  if (at < text.length) parts.push(<Fragment key="end">{text.slice(at)}</Fragment>);
  return <>{parts}</>;
}

const WHEN = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'short' });

/** `Oct 23, 2026, 9:00 AM`, or the raw text when it is not a date. */
export function formatWhen(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : WHEN.format(date);
}

const RELATIVE = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });

/** "20 minutes ago", "yesterday"; the raw text when it is not a date. */
export function relativeWhen(iso: string, now: number = Date.now()): string {
  const at = Date.parse(iso);
  if (Number.isNaN(at)) return iso;
  const minutes = Math.round((at - now) / 60_000);
  const abs = Math.abs(minutes);
  if (abs < 1) return 'just now';
  if (abs < 60) return RELATIVE.format(minutes, 'minute');
  if (abs < 1440) return RELATIVE.format(Math.round(minutes / 60), 'hour');
  return RELATIVE.format(Math.round(minutes / 1440), 'day');
}

/** A time with the exact time in the `title`. */
export function When({ iso }: { iso: string }) {
  return (
    <time dateTime={iso} title={formatWhen(iso)}>
      {formatWhen(iso)}
    </time>
  );
}

/** A relative time with the exact time in the `title`. */
export function RelativeWhen({ iso }: { iso: string }) {
  return (
    <time dateTime={iso} title={formatWhen(iso)}>
      {relativeWhen(iso)}
    </time>
  );
}
