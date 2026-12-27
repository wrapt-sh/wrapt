import { Icon, Kbd } from '@wrapt/ui';
import { ArrowRight, Clock, Link2, MessageSquare, Zap } from 'lucide-react';
import { Fragment, type ReactNode } from 'react';
import { iconFor } from '../frame/icons';
import type { Range } from './match';
import type { PaletteItem } from './types';

/** `text` with `<mark>` around the `[start, end)` UTF-16 ranges. */
export function Highlighted({
  text,
  ranges,
}: {
  text: string;
  ranges: readonly Range[] | undefined;
}) {
  if (!ranges || ranges.length === 0) return <>{text}</>;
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

function rowIcon(item: PaletteItem, moduleIcon: string | undefined) {
  switch (item.kind) {
    case 'command':
      return Zap;
    case 'nav':
      return ArrowRight;
    case 'ask':
      return MessageSquare;
    case 'recent':
      return iconFor(moduleIcon) ?? Clock;
    case 'exact':
    case 'entity':
      return iconFor(moduleIcon) ?? Link2;
  }
}

/**
 * The default row (icon, title with highlights, subtitle, key) for every kind of item; an entity
 * row of a module with a `search[kind]` component uses that instead. The subtitle and key are
 * `--fg-2`: `--fg-3` on the highlighted row's background fails contrast (the spike's axe run).
 */
export function PaletteRow({
  item,
  moduleIcon,
  shortcut,
  chip,
}: {
  item: PaletteItem;
  /** The project chip of an all-projects result. */
  chip?: ReactNode;
  moduleIcon?: string | undefined;
  /** The key hint, already formatted for the platform. */
  shortcut?: readonly string[] | undefined;
}) {
  const showKey = item.kind === 'entity' && item.ref !== undefined;
  return (
    <>
      <Icon icon={rowIcon(item, moduleIcon)} />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">
          <Highlighted text={item.title} ranges={item.highlights} />
        </span>
        {item.subtitle ? <span className="truncate text-sm text-fg-2">{item.subtitle}</span> : null}
      </span>
      {chip}
      {showKey ? <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span> : null}
      {shortcut && shortcut.length > 0 ? (
        <span className="flex shrink-0 gap-1">
          {shortcut.map((key) => (
            <Kbd key={key}>{key}</Kbd>
          ))}
        </span>
      ) : null}
    </>
  );
}
