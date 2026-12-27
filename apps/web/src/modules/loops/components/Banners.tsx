import { Button, Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import { usePerson } from '@/shell/sdk';
import { pauseBanner } from '../format';
import type { Loop } from '../types';
import type { Notice } from '../hooks/useLoopWrites';

/** The mockup's `.linkrow` with a warn border: a notice under the header. */
export function Banner({
  label,
  tone = 'warn',
  children,
  action,
}: {
  label: string;
  tone?: 'warn' | 'bad';
  children: React.ReactNode;
  action?: React.ReactNode;
}) {
  return (
    <div
      role="note"
      aria-label={label}
      className={`flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border px-2.5 py-1.75 text-[12.5px] ${tone === 'bad' ? 'border-bad' : 'border-warn'}`}
    >
      <Icon icon={Info} size={13} />
      <span className="min-w-0 flex-1">{children}</span>
      {action}
    </div>
  );
}

/** The pause banner, worded per cause; a manual pause names who paused it (from `updated_by`). */
export function PauseBanner({ loop }: { loop: Loop }) {
  const by = usePerson(loop.paused?.cause === 'manual' ? loop.updated_by.user_id : undefined);
  if (!loop.paused) return null;
  const name = by.person?.display_name;
  return (
    <Banner label="Pause">
      {pauseBanner(loop.paused, name === undefined ? {} : { by: name })}
    </Banner>
  );
}

/** The loop's template or class cannot run here: the API's reason, in words. */
export function UnavailableBanner({ text }: { text: string }) {
  return <Banner label="Unavailable">{text}</Banner>;
}

/** What the last write said (an error, or a 412's "this loop changed"). */
export function NoticeBanner({ notice, onDismiss }: { notice: Notice; onDismiss: () => void }) {
  return (
    <div
      role="alert"
      className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-bad px-2.5 py-1.75 text-[12.5px]"
    >
      <Icon icon={Info} size={13} />
      <span className="min-w-0 flex-1">
        <b className="font-medium">{notice.title}.</b> {notice.text}
      </span>
      <Button size="sm" variant="ghost" onClick={onDismiss}>
        Dismiss
      </Button>
    </div>
  );
}
