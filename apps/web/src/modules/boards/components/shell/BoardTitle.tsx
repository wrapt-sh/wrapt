import { useEffect, useRef, useState, type KeyboardEvent } from 'react';

/** The most characters of a board title (the server's limit). */
export const TITLE_MAX = 255;

/** A title is 1 to 255 characters after trimming. */
export const isValidTitle = (title: string): boolean =>
  title.trim().length >= 1 && title.length <= TITLE_MAX;

/**
 * The board's title in the breadcrumb (mockup `.crumb.cur`). People who can edit click it to
 * rename: Enter or a blur saves, Escape puts the old title back, an empty title is refused.
 */
export function BoardTitle({
  title,
  editable,
  onSave,
}: {
  title: string;
  editable: boolean;
  onSave: (title: string) => void;
}) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(title);
  const input = useRef<HTMLInputElement>(null);
  const done = useRef(false);

  useEffect(() => {
    if (editing) {
      input.current?.focus();
      input.current?.select();
    }
  }, [editing]);

  const finish = (save: boolean): void => {
    if (done.current) return;
    done.current = true;
    const next = draft.trim();
    if (save && isValidTitle(draft) && next !== title) onSave(next);
    setEditing(false);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>): void => {
    // The canvas shortcuts must not see the keys typed into the field.
    event.stopPropagation();
    if (event.key === 'Enter') {
      event.preventDefault();
      finish(true);
    } else if (event.key === 'Escape') {
      event.preventDefault();
      finish(false);
    }
  };

  if (editing) {
    return (
      <input
        ref={input}
        aria-label="Board title"
        value={draft}
        maxLength={TITLE_MAX}
        aria-invalid={!isValidTitle(draft) || undefined}
        className="h-6 max-w-[40ch] min-w-0 rounded-sm border border-line-2 bg-surface px-1.5 text-[13px] text-fg outline-none focus-visible:border-accent"
        onChange={(event) => {
          setDraft(event.target.value);
        }}
        onKeyDown={onKeyDown}
        onBlur={() => {
          finish(true);
        }}
      />
    );
  }
  if (!editable) {
    return (
      <span aria-current="page" className="min-w-0 truncate text-fg">
        {title}
      </span>
    );
  }
  return (
    <button
      type="button"
      aria-current="page"
      title="Rename"
      className="min-w-0 cursor-text truncate rounded-sm text-fg hover:bg-hover"
      onClick={() => {
        done.current = false;
        setDraft(title);
        setEditing(true);
      }}
    >
      {title}
    </button>
  );
}
