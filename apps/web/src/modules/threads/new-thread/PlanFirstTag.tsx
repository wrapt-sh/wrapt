import { Icon } from '@wrapt/ui';
import { ClipboardList, X } from 'lucide-react';
import type { ReactNode } from 'react';

/**
 * The *Plan first* tag of a composer's tag row (mockup `composerHTML`, `nc-tag on`): the next
 * message starts with a plan the person approves. The × turns it off. Shared by the new-thread and
 * the follow-up composer.
 */
export function PlanFirstTag({ onOff }: { onOff?: (() => void) | undefined }): ReactNode {
  return (
    <span className="inline-flex h-6 max-w-80 items-center gap-1.25 rounded-md bg-sunken pr-1 pl-2 text-xs text-accent-ink shadow-[inset_0_0_0_1px_var(--color-line)]">
      <Icon icon={ClipboardList} size={13} className="flex-none" />
      <span>Plan first</span>
      {onOff ? (
        <button
          type="button"
          aria-label="Turn off plan first"
          onClick={onOff}
          className="grid size-4.5 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
        >
          <Icon icon={X} size={13} />
        </button>
      ) : null}
    </span>
  );
}
