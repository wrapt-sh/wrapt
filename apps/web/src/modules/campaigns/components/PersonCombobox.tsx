import { Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { usePluginEnabled } from '@/shell/sdk';
import { personSearchQuery, toPersonHits, type PersonHit } from '../api';

/**
 * A search box over the CRM's people: type a name, pick one, `onPick` gets the person (its key is
 * what the API takes) and `onPick(null)` fires when the text is edited again. WAI-ARIA combobox
 * with a listbox; arrows move, Enter picks. Names and companies are shown, never keys.
 */
export function PersonCombobox({
  id,
  label,
  onPick,
}: {
  id: string;
  label: string;
  onPick: (person: PersonHit | null) => void;
}) {
  // The people are the CRM's: while that plugin is not enabled there is no search to make (PL7).
  const crm = usePluginEnabled('crm');
  const [text, setText] = useState('');
  const [picked, setPicked] = useState(false);
  const [active, setActive] = useState(0);
  const listId = useId();
  const search = text.trim();
  const open = crm && search !== '' && !picked;
  const result = useQuery({ ...personSearchQuery(search), enabled: open, select: toPersonHits });
  const items = open ? (result.data ?? []) : [];
  const option = (index: number) => `${listId}-${String(index)}`;
  const choose = (person: PersonHit): void => {
    setText(person.name);
    setPicked(true);
    onPick(person);
  };
  return (
    <div className="relative">
      <Input
        id={id}
        type="text"
        role="combobox"
        aria-label={label}
        aria-autocomplete="list"
        aria-expanded={open}
        aria-controls={listId}
        {...(open && items[active] ? { 'aria-activedescendant': option(active) } : {})}
        autoComplete="off"
        value={text}
        disabled={!crm}
        placeholder={crm ? 'Search people by name' : 'The CRM is not enabled'}
        onChange={(event) => {
          setText(event.target.value);
          setPicked(false);
          setActive(0);
          onPick(null);
        }}
        onKeyDown={(event) => {
          if (event.key === 'ArrowDown') {
            event.preventDefault();
            setActive((i) => Math.min(i + 1, items.length - 1));
          } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setActive((i) => Math.max(i - 1, 0));
          } else if (event.key === 'Enter') {
            const hit = items[active];
            if (open && hit) {
              event.preventDefault();
              choose(hit);
            }
          } else if (event.key === 'Escape' && open) {
            event.stopPropagation();
            setPicked(true);
          }
        }}
      />
      <ul
        id={listId}
        role="listbox"
        aria-label={`${label} results`}
        hidden={!open}
        className="mt-1 max-h-56 overflow-auto rounded-sm border border-line bg-surface"
      >
        {items.map((person, index) => (
          // Keys are handled on the combobox input (`aria-activedescendant`), as the pattern wants.
          // eslint-disable-next-line jsx-a11y/click-events-have-key-events
          <li
            key={person.key}
            id={option(index)}
            role="option"
            aria-selected={index === active}
            className="flex cursor-pointer items-baseline justify-between gap-3 px-2.5 py-1.5 text-md aria-selected:bg-hover"
            onMouseEnter={() => {
              setActive(index);
            }}
            onMouseDown={(event) => {
              event.preventDefault();
            }}
            onClick={() => {
              choose(person);
            }}
          >
            <span>{person.name}</span>
            {person.company ? <span className="text-sm text-fg-3">{person.company}</span> : null}
          </li>
        ))}
        {open && result.isPending ? (
          <li role="presentation" className="px-2.5 py-1.5 text-fg-3">
            Searching…
          </li>
        ) : null}
        {open && result.isError ? (
          <li role="presentation" className="flex items-center justify-between px-2.5 py-1.5">
            <span className="text-bad-ink">The search failed.</span>
            <button
              type="button"
              className="text-sm text-fg-2 underline"
              onMouseDown={(event) => {
                event.preventDefault();
              }}
              onClick={() => {
                void result.refetch();
              }}
            >
              Retry
            </button>
          </li>
        ) : null}
        {open && result.isSuccess && items.length === 0 ? (
          <li role="presentation" className="px-2.5 py-1.5 text-fg-3">
            No person matches. Use “New person” to add one.
          </li>
        ) : null}
      </ul>
    </div>
  );
}
