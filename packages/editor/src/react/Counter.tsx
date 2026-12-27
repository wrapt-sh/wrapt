import type { Editor } from '@tiptap/core';
import { useEditorState } from '@tiptap/react';
import { useEffect, useRef, useState } from 'react';

type CharacterStorage = { characters(): number };

/**
 * The draft counter: "123 / 280", "Over by 12" past the limit (text plus `--bad-ink`, never colour
 * alone). Typing past the limit is allowed. A polite live region speaks only when the count
 * crosses the limit, not on every keystroke.
 */
export function Counter({ editor, max }: { editor: Editor; max: number }) {
  const count = useEditorState({
    editor,
    selector: ({ editor: current }) =>
      (current.storage['characterCount'] as CharacterStorage | undefined)?.characters() ?? 0,
  });
  const over = count > max;
  const [announcement, setAnnouncement] = useState('');
  const wasOver = useRef(false);
  useEffect(() => {
    if (over === wasOver.current) return;
    wasOver.current = over;
    setAnnouncement(over ? `Over by ${String(count - max)}` : '');
  }, [over, count, max]);
  return (
    <>
      <span className="wrapt-counter" {...(over ? { 'data-over': 'true' } : {})}>
        {over ? `Over by ${String(count - max)}` : `${String(count)} / ${String(max)}`}
      </span>
      <span className="wrapt-sr-only" role="status" aria-live="polite">
        {announcement}
      </span>
    </>
  );
}
