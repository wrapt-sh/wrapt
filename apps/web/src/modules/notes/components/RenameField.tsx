import { Input } from '@wrapt/ui';
import type { Ref } from 'react';
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import { isValidTitle, TITLE_MAX } from '../patch';

export interface RenameFieldProps {
  value: string;
  /** The accessible name of the field. */
  label: string;
  /** Called with the trimmed new title, only when it is valid and differs from `value`. */
  onSave: (title: string) => void;
  /** Called after Enter, Escape or a blur that ended the edit (the tree closes its field). */
  onDone?: () => void;
  /** Focus and select the text when the field appears. */
  selectOnMount?: boolean;
  disabled?: boolean;
  id?: string;
  className?: string;
  placeholder?: string;
  /**
   * Saved when the field is cleared (the tree's page title may not be empty, so a page without a
   * title is stored as this). The field then shows empty.
   */
  emptyValue?: string;
  /**
   * A block that wraps and grows with its text (the page title, mockup `.page-title`): a one-row
   * `textarea`, balanced, without a resize handle. Enter still saves; it never inserts a newline.
   */
  multiline?: boolean;
}

/**
 * An inline title field (WK2b D5): Enter or blur saves, Escape reverts, 1 to 255 characters. An
 * empty title is refused with a message; a blur with an invalid title puts the old one back.
 */
export function RenameField({
  value,
  label,
  onSave,
  onDone,
  selectOnMount = false,
  disabled = false,
  id,
  className,
  placeholder,
  emptyValue,
  multiline = false,
}: RenameFieldProps) {
  const [draft, setDraft] = useState(value);
  const [invalid, setInvalid] = useState(false);
  const input = useRef<HTMLInputElement | HTMLTextAreaElement | null>(null);
  const finished = useRef(false);
  const messageId = useId();

  useEffect(() => {
    if (selectOnMount) {
      input.current?.focus();
      input.current?.select();
    }
  }, [selectOnMount]);

  // A change from elsewhere (another tab, the server's answer) shows unless the user is typing.
  useEffect(() => {
    if (document.activeElement !== input.current) setDraft(value);
  }, [value]);

  // The textarea grows to its text, and again when the column's width changes the wrapping.
  useLayoutEffect(() => {
    const field = input.current;
    if (!multiline || !(field instanceof HTMLTextAreaElement)) return;
    const fit = () => {
      field.style.height = 'auto';
      field.style.height = `${String(field.scrollHeight)}px`;
    };
    fit();
    if (typeof ResizeObserver === 'undefined') return;
    let width = field.clientWidth;
    const observer = new ResizeObserver(() => {
      if (field.clientWidth === width) return;
      width = field.clientWidth;
      fit();
    });
    observer.observe(field);
    return () => {
      observer.disconnect();
    };
  }, [multiline, draft]);

  const commit = (): boolean => {
    if (emptyValue !== undefined && draft.trim() === '') {
      // An empty field means "no title": nothing to save when it already was, else save the stored word.
      if (value !== '') onSave(emptyValue);
      setDraft('');
      return true;
    }
    if (!isValidTitle(draft)) return false;
    const next = draft.trim();
    if (next !== value) onSave(next);
    setDraft(next);
    return true;
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => {
    // The tree and the shortcuts must not see the keys typed into the field.
    event.stopPropagation();
    if (event.key === 'Enter') {
      event.preventDefault();
      if (commit()) {
        setInvalid(false);
        finished.current = onDone !== undefined;
        onDone?.();
      } else setInvalid(true);
    } else if (event.key === 'Escape') {
      event.preventDefault();
      setDraft(value);
      setInvalid(false);
      finished.current = onDone !== undefined;
      onDone?.();
    }
  };

  const shared = {
    id,
    disabled,
    value: draft,
    maxLength: TITLE_MAX,
    'aria-label': label,
    placeholder,
    'aria-invalid': invalid || undefined,
    'aria-describedby': invalid ? messageId : undefined,
    onKeyDown,
    onBlur: () => {
      if (finished.current) {
        finished.current = false;
        return;
      }
      if (!commit()) setDraft(value);
      setInvalid(false);
      onDone?.();
    },
  };
  return (
    <>
      {multiline ? (
        <textarea
          {...shared}
          ref={input as Ref<HTMLTextAreaElement>}
          rows={1}
          className={`block w-full resize-none overflow-hidden [text-wrap:balance] ${className ?? ''}`}
          onChange={(event) => {
            // A title is one line: pasted line breaks become spaces.
            setDraft(event.target.value.replace(/\s*[\r\n]+\s*/g, ' '));
            setInvalid(false);
          }}
        />
      ) : (
        <Input
          {...shared}
          ref={input as Ref<HTMLInputElement>}
          className={className}
          onChange={(event) => {
            setDraft(event.target.value);
            setInvalid(false);
          }}
        />
      )}
      {invalid && (
        <span id={messageId} role="alert" className="text-sm text-bad-ink">
          Use 1 to {String(TITLE_MAX)} characters.
        </span>
      )}
    </>
  );
}
