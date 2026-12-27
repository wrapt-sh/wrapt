import { Tooltip, TooltipContent, TooltipTrigger } from '@wrapt/ui';
import type { ReactElement } from 'react';
import { useWriteState } from '@/data/write-guard';

/**
 * A control that writes: while the browser is offline or the server is read-only (plan D20), the
 * control is disabled and a tooltip on a focusable wrapper says why ("Offline" or "Read-only
 * maintenance"). A disabled button takes no pointer or focus, so the wrapper carries the tip.
 * Render-prop: `children(disabled)` returns the control with its `disabled` state applied.
 */
export function WriteGate({
  children,
}: {
  children: (disabled: boolean, reason: string | null) => ReactElement;
}) {
  const { disabled, label } = useWriteState();
  if (!disabled) return children(false, null);
  return (
    <Tooltip>
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the focus target of a disabled control's tooltip */}
      <TooltipTrigger render={<span tabIndex={0} className="inline-flex" />}>
        {children(true, label)}
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

/** A line that tells why writes are off; renders nothing when they are on. */
export function WriteNote() {
  const { disabled, label } = useWriteState();
  if (!disabled) return null;
  return (
    <p role="status" className="text-sm text-fg-2">
      {label}: changes are disabled until it is over.
    </p>
  );
}
