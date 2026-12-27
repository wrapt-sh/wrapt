import { Icon } from '@wrapt/ui';
import { X } from 'lucide-react';
import { useRef, type KeyboardEvent } from 'react';
import { addressError } from './validate';
import type { Recipient } from './types';

/**
 * The To field: a chip per recipient (name, address, remove) and a text box; Enter or a comma
 * adds what was typed. Mockup `.ml-to`, `.ml-rcpt`, `.ml-toq` (`mockup/mail.js` `mlChip`).
 */
export function RecipientField({
  id,
  recipients,
  onChange,
  query,
  onQueryChange,
  onProblem,
  labelledBy,
}: {
  id: string;
  recipients: readonly Recipient[];
  onChange: (next: Recipient[]) => void;
  /** The text typed and not yet added. */
  query: string;
  onQueryChange: (value: string) => void;
  /** An address that is not valid: the dialog shows the message on its error line. */
  onProblem: (message: string) => void;
  /** The id of the visible label, when it is not a `<label for>`. */
  labelledBy?: string;
}) {
  const input = useRef<HTMLInputElement>(null);

  const add = (): boolean => {
    const value = query.trim().replace(/,$/, '').trim();
    if (value === '') return false;
    const problem = addressError(value);
    if (problem !== '') {
      onProblem(problem);
      return true;
    }
    onProblem('');
    onQueryChange('');
    if (!recipients.some((r) => r.email.toLowerCase() === value.toLowerCase()))
      onChange([...recipients, { name: value.split('@')[0] ?? value, email: value }]);
    return true;
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>): void => {
    // Cmd or Ctrl+Enter is the dialog's Send, not an add.
    if (event.metaKey || event.ctrlKey) return;
    if (event.key === 'Enter' || event.key === ',') {
      event.preventDefault();
      add();
    } else if (event.key === 'Backspace' && query === '' && recipients.length > 0) {
      onChange(recipients.slice(0, -1));
    }
  };

  return (
    <div
      data-slot="recipient-field"
      className="flex min-h-8 flex-wrap items-center gap-1.25 rounded-sm border border-line-control bg-surface px-1.25 py-0.75 focus-within:border-accent focus-within:[box-shadow:var(--ring-focus)]"
    >
      {recipients.map((r, index) => (
        <span
          key={r.email}
          title={r.email}
          data-slot="recipient-chip"
          className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-line bg-sunken pr-1 pl-2 text-sm"
        >
          <span className="font-medium">{r.name}</span>
          <span className="font-mono text-xs text-fg-3">{r.email}</span>
          <button
            type="button"
            aria-label={`Remove ${r.name}`}
            onClick={() => {
              onChange(recipients.filter((_, i) => i !== index));
              input.current?.focus();
            }}
            className="inline-grid size-4.5 cursor-pointer place-items-center rounded-xs text-fg-3 hover:bg-hover hover:text-fg"
          >
            <Icon icon={X} size={12} />
          </button>
        </span>
      ))}
      <input
        ref={input}
        id={id}
        {...(labelledBy === undefined ? {} : { 'aria-labelledby': labelledBy })}
        value={query}
        autoComplete="off"
        placeholder={recipients.length > 0 ? '' : 'Add an address'}
        onChange={(event) => {
          onQueryChange(event.target.value);
        }}
        onKeyDown={onKeyDown}
        className="h-6 min-w-30 flex-1 border-0 bg-transparent text-md text-fg outline-none placeholder:text-fg-3"
      />
    </div>
  );
}
