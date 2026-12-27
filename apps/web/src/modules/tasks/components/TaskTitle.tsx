import { Button, DrawerTitle, Input } from '@wrapt/ui';
import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent } from 'react';
import type { PeekTitleProps } from '@/shell/sdk';

export function TaskTitle({
  title,
  disabled,
  onSave,
  titleProps,
  large = false,
}: {
  title: string;
  disabled: boolean;
  onSave: (title: string) => void;
  titleProps?: PeekTitleProps;
  /** The full page's large title; the peek keeps the compact size. */
  large?: boolean;
}) {
  const [draft, setDraft] = useState<{ value: string; base: string } | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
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
  const id = useId();
  const editing = draft !== null;
  useEffect(() => {
    if (editing) {
      input.current?.focus();
      input.current?.select();
    }
  }, [editing]);
  const close = () => {
    setDraft(null);
    requestAnimationFrame(() => heading.current?.focus());
  };
  const start = () => {
    if (!disabled) setDraft({ value: title, base: title });
  };
  const titleClass = editing
    ? 'sr-only'
    : `min-w-0 font-semibold break-words outline-none ${large ? 'text-[24px] leading-8 tracking-[-0.02em]' : 'text-[20px] leading-7 tracking-[-0.01em]'}`;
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
      {title}
    </button>
  );
  return (
    <div className="min-w-0 flex-1 space-y-2">
      {titleProps ? (
        <DrawerTitle
          {...titleProps}
          ref={bindHeading}
          className={titleClass}
          onKeyDown={onKeyDown}
          onClick={start}
        >
          {editing ? title : text}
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
          {editing ? title : text}
        </h2>
      )}
      {draft && (
        <form
          className="space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (draft.value.trim() && !disabled) {
              onSave(draft.value.trim());
              close();
            }
          }}
        >
          <label htmlFor={id} className="sr-only">
            Title
          </label>
          <Input
            id={id}
            ref={input}
            value={draft.value}
            required
            maxLength={255}
            disabled={disabled}
            onChange={(e) => {
              setDraft({ ...draft, value: e.target.value });
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.stopPropagation();
                close();
              }
            }}
          />
          {title !== draft.base && title !== draft.value && (
            <div role="status" className="text-sm text-fg-2">
              <p>The title changed while you were editing.</p>
              <Button
                size="sm"
                onClick={() => {
                  setDraft({ value: title, base: title });
                }}
              >
                Use new title: {title}
              </Button>
            </div>
          )}
          <div className="flex gap-2">
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={disabled || !draft.value.trim()}
            >
              Save title
            </Button>
            <Button size="sm" onClick={close}>
              Cancel
            </Button>
          </div>
        </form>
      )}
    </div>
  );
}
