import { threadGlyph, type GlyphInput, type ThreadGlyph } from '../format';

/** The dot of each glyph: mockup `.th-st.working|waiting|idle|failed` (threads.css 61-66), by token. */
const DOT: Record<ThreadGlyph, string> = {
  working:
    'size-[11px] animate-[spin_.8s_linear_infinite] border-[1.5px] border-line-2 border-t-fg-2 motion-reduce:animate-none',
  waiting: 'size-2 bg-warn shadow-[0_0_0_3px_color-mix(in_oklab,var(--warn)_28%,transparent)]',
  idle: 'size-2 border-[1.5px] border-fg-3 opacity-55',
  failed: 'size-2 bg-bad',
};

/**
 * The status slot at the end of a list row (mockup `stIcon`): a 14 px box with the glyph, named
 * and titled by the tooltip. A done thread draws no glyph, but its slot keeps the tooltip
 * ("Done: result"); `showDone` draws the done colour there (a task's agent box, where every row has
 * a state).
 */
export function ThreadStateGlyph({
  thread,
  runner,
  showDone = false,
}: {
  thread: GlyphInput;
  runner?: string | null;
  showDone?: boolean;
}) {
  const { glyph, tip } = threadGlyph(thread, runner);
  return (
    <span
      role="img"
      aria-label={tip}
      title={tip}
      data-slot="thread-glyph"
      data-glyph={glyph ?? 'none'}
      className="grid size-3.5 flex-none place-items-center"
    >
      {glyph ? (
        <span className={`box-border block rounded-full ${DOT[glyph]}`} />
      ) : showDone ? (
        <span className="block size-2 rounded-full bg-st-done" />
      ) : null}
    </span>
  );
}
