import { DrawerTitle, Input } from '@wrapt/ui';
import { useCallback, useEffect, useRef, useState, type KeyboardEvent } from 'react';
import type { PeekTitleProps } from '@/shell/sdk';

/**
 * The company's name as the page's heading, edited in place (the mockup's `coTitle`): a click or
 * Enter on the focused heading opens a field; Enter or leaving it saves, Escape drops the edit. The
 * page's title is large; the peek keeps the compact size and its `titleProps` (the dialog's title).
 */
export function CompanyTitle({
  name,
  disabled,
  onSave,
  titleProps,
  large = false,
}: {
  name: string;
  disabled: boolean;
  onSave: (name: string) => void;
  titleProps?: PeekTitleProps;
  large?: boolean;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  // The edit ends once: Enter saves and the field unmounts, which may also blur it.
  const settled = useRef(true);
  // The name the edit started from: a rename that lands meanwhile never counts as the user's change.
  const baseline = useRef(name);
  const bindTitle = titleProps?.ref;
  const bindHeading = useCallback(
    (node: HTMLHeadingElement | null) => {
      heading.current = node;
      const cleanup = bindTitle?.(node);
      if (typeof cleanup === 'function')
        return () => {
          heading.current = null;
          cleanup();
        };
    },
    [bindTitle],
  );
  // Enter and Escape return to the heading once the field is gone (no timer that could land late).
  const restoreFocus = useRef(false);
  const editing = draft !== null;
  useEffect(() => {
    if (editing) {
      input.current?.focus();
      input.current?.select();
    } else if (restoreFocus.current) {
      restoreFocus.current = false;
      heading.current?.focus();
    }
  }, [editing]);
  const start = () => {
    if (disabled) return;
    settled.current = false;
    baseline.current = name;
    setDraft(name);
  };
  const finish = (save: boolean, restoreFocusAfter: boolean) => {
    if (settled.current) return;
    settled.current = true;
    const next = draft?.trim() ?? '';
    setDraft(null);
    if (save && next !== '' && next !== baseline.current && next !== name && !disabled)
      onSave(next);
    // Enter and Escape return to the heading; a blur keeps the focus where the user moved it.
    restoreFocus.current = restoreFocusAfter;
  };
  const size = large
    ? 'text-[26px] leading-[1.25] tracking-[-0.02em]'
    : 'text-[19px] leading-[1.3] tracking-[-0.015em]';
  const titleClass = editing ? 'sr-only' : `min-w-0 font-semibold break-words outline-none ${size}`;
  const onKeyDown = (event: KeyboardEvent<HTMLHeadingElement>) => {
    if (event.target === event.currentTarget && event.key === 'Enter') {
      event.preventDefault();
      start();
    }
  };
  const text = (
    <button
      type="button"
      disabled={disabled}
      className="w-full cursor-text text-left outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
      onClick={start}
    >
      {name}
    </button>
  );
  return (
    <div className="min-w-0">
      {titleProps ? (
        <DrawerTitle
          {...titleProps}
          ref={bindHeading}
          className={titleClass}
          onKeyDown={onKeyDown}
          onClick={start}
        >
          {editing ? name : text}
        </DrawerTitle>
      ) : (
        // Enter on the programmatically focused heading starts the same editor as its button.
        // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
        <h2
          ref={heading}
          tabIndex={-1}
          className={titleClass}
          onKeyDown={onKeyDown}
          onClick={start}
        >
          {editing ? name : text}
        </h2>
      )}
      {draft !== null && (
        <Input
          ref={input}
          aria-label="Company name"
          value={draft}
          required
          maxLength={200}
          disabled={disabled}
          className={`h-auto py-1 font-semibold ${size}`}
          onChange={(event) => {
            setDraft(event.target.value);
          }}
          onBlur={() => {
            finish(true, false);
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault();
              finish(true, true);
            } else if (event.key === 'Escape') {
              event.stopPropagation();
              finish(false, true);
            }
          }}
        />
      )}
    </div>
  );
}
