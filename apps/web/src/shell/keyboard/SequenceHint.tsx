import { Kbd } from '@wrapt/ui';
import { formatKeys } from './keys';
import { useShortcutRuntime, useShortcutState } from './hooks';

/**
 * "G…" at the bottom left while a sequence waits for its next chord (800 ms). The status region is
 * always in the page, so screen readers announce the text when it appears.
 */
export function SequenceHint() {
  const { platform } = useShortcutRuntime();
  const pending = useShortcutState((s) => s.pending);
  const text = pending ? `${formatKeys(pending.chords, platform).join(' ')}…` : '';
  return (
    <div
      role="status"
      aria-label="Shortcut sequence"
      className="pointer-events-none fixed bottom-4 left-4 z-(--z-toast)"
    >
      {text && (
        <Kbd className="bg-surface px-2 py-1 text-md text-fg-2 shadow-md" data-slot="sequence-hint">
          {text}
        </Kbd>
      )}
    </div>
  );
}
