import type { ReactNode } from 'react';
import { clockTime } from '../format';

/** The 28 px column the mockup keeps empty under a message's avatar. */
export function Gutter() {
  return <span aria-hidden="true" className="w-7 flex-none" />;
}

/** A row of the conversation: a mark or a gutter, then the body. */
export function MsgShell({ lead, children }: { lead: ReactNode; children: ReactNode }) {
  return (
    <div className="flex max-w-195 min-w-0 gap-2.5">
      {lead}
      <div className="flex min-w-0 flex-1 flex-col gap-1">{children}</div>
    </div>
  );
}

export function Who({ name, at, extra }: { name: ReactNode; at: string; extra?: ReactNode }) {
  return (
    <div className="flex items-center gap-2 text-sm text-fg-3">
      <b className="font-semibold text-fg">{name}</b>
      <time dateTime={at}>{at ? clockTime(at) : ''}</time>
      {extra}
    </div>
  );
}
