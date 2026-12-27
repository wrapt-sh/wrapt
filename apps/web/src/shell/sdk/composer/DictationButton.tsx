import { Button, Icon, Spinner } from '@wrapt/ui';
import { Mic } from 'lucide-react';
import { useLayoutEffect, useRef, type RefObject } from 'react';
import type { Dictation } from './use-dictation';

/** The composer's mic button (mockup `.nc-ib`). Hidden wherever on-device dictation cannot run. */
export function DictationButton({
  dictation,
  disabled,
}: {
  dictation: Dictation;
  disabled?: boolean;
}) {
  if (!dictation.supported) return null;
  const { listening, preparing } = dictation;
  return (
    <Button
      variant="ghost"
      size="icon"
      className={
        listening ? 'size-7.5 rounded-md text-bad-ink hover:text-bad-ink' : 'size-7.5 rounded-md'
      }
      aria-label={listening ? 'Stop dictation' : 'Dictate'}
      title={listening ? 'Stop dictation (Esc)' : 'Dictate'}
      aria-pressed={listening}
      disabled={disabled || preparing}
      onClick={dictation.toggle}
    >
      {preparing ? <Spinner label="Preparing dictation" /> : <Icon icon={Mic} size={16} />}
    </Button>
  );
}

/**
 * Shows the interim words greyed. A textarea cannot colour part of its text, so while words are
 * interim the textarea's text turns transparent and this overlay repeats the same text on top.
 * Render it as a sibling of the textarea: the overlay is absolutely positioned, so their shared
 * positioned ancestor must be the containing block of both.
 */
export function DictationGhost({
  dictation,
  value,
  textarea,
}: {
  dictation: Dictation;
  value: string;
  textarea: RefObject<HTMLTextAreaElement | null>;
}) {
  const { interim } = dictation;
  const active = interim !== undefined;
  const overlay = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    if (!active) return;
    return attachGhost(textarea.current, overlay.current);
  }, [active, textarea]);

  // The box can grow or scroll as words arrive: follow it on every change.
  useLayoutEffect(() => {
    if (active) placeGhost(textarea.current, overlay.current);
  }, [active, value, textarea]);

  if (!interim) return null;
  return (
    <div
      ref={overlay}
      aria-hidden="true"
      className="pointer-events-none absolute overflow-hidden break-words whitespace-pre-wrap"
    >
      {value.slice(0, interim.start)}
      <span data-interim className="text-fg-3">
        {value.slice(interim.start, interim.end)}
      </span>
      {value.slice(interim.end)}
    </div>
  );
}

function syncScroll(el: HTMLTextAreaElement | null, ghost: HTMLDivElement | null): void {
  if (el && ghost) ghost.scrollTop = el.scrollTop;
}

/** Puts the overlay over the textarea's content box (border excluded, padding included). */
function placeGhost(el: HTMLTextAreaElement | null, ghost: HTMLDivElement | null): void {
  if (!el || !ghost) return;
  Object.assign(ghost.style, {
    left: `${String(el.offsetLeft + el.clientLeft)}px`,
    top: `${String(el.offsetTop + el.clientTop)}px`,
    width: `${String(el.clientWidth)}px`,
    height: `${String(el.clientHeight)}px`,
  });
  syncScroll(el, ghost);
}

/** Longhands only: some engines serialize computed shorthands (`font`, `padding`) as "". */
const TEXT_METRICS = [
  'fontFamily',
  'fontSize',
  'fontStyle',
  'fontWeight',
  'fontStretch',
  'fontVariant',
  'lineHeight',
  'letterSpacing',
  'wordSpacing',
  'tabSize',
  'textIndent',
  'textTransform',
  'paddingTop',
  'paddingRight',
  'paddingBottom',
  'paddingLeft',
] as const;

/**
 * Copies the textarea's text metrics onto the overlay, hides the textarea's own text (the caret
 * keeps its colour) and keeps the scroll position in step. Returns the undo.
 */
function attachGhost(el: HTMLTextAreaElement | null, ghost: HTMLDivElement | null): () => void {
  if (!el || !ghost) return () => undefined;
  const cs = getComputedStyle(el);
  const color = cs.color;
  const inline = { color: el.style.color, caretColor: el.style.caretColor };
  for (const key of TEXT_METRICS) ghost.style[key] = cs[key];
  ghost.style.color = color;
  placeGhost(el, ghost);
  el.style.caretColor = color;
  el.style.color = 'transparent';
  const onScroll = () => {
    syncScroll(el, ghost);
  };
  el.addEventListener('scroll', onScroll);
  // The composer grows the box after this overlay's own effects have run: follow the resize, so
  // words that wrap onto a new line are not clipped until the next result.
  const resize =
    typeof ResizeObserver === 'undefined'
      ? undefined
      : new ResizeObserver(() => {
          placeGhost(el, ghost);
        });
  resize?.observe(el);
  return () => {
    resize?.disconnect();
    el.removeEventListener('scroll', onScroll);
    el.style.color = inline.color;
    el.style.caretColor = inline.caretColor;
  };
}
