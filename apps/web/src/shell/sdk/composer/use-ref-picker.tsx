import {
  useEffect,
  useId,
  useState,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from 'react';
import { useEditorServices } from '../../editor/services';

/** One hit of the `[[` search. */
export interface RefPick {
  ref: string;
  title: string;
  kind?: string;
}
type Suggestion = RefPick;

const OPEN_REF = /\[\[([^\]\n]*)$/;

/** The textarea attributes the open list needs (`aria-controls` and the active option). */
interface PickerAria {
  'aria-autocomplete': 'list';
  'aria-controls': string | undefined;
  'aria-activedescendant': string | undefined;
}

/**
 * The `[[` reference picker, shared by the follow-up composer, the new-thread composer
 * (THR-FR-21, THR-FR-52) and Home's box (plan E2, E3): the text before the caret, `[[` and what
 * follows it is searched through the shell; arrows move, Enter or Tab pick, Escape closes.
 * `onKeyDown` returns whether it handled the key, so a send on Enter never fires while the list
 * is open. A pick writes `[[REF]] ` into the text; with `onPick` (Home's pills) it takes the
 * `[[query` out of the text instead and hands the hit over.
 */
export function useRefPicker(
  area: RefObject<HTMLTextAreaElement | null>,
  text: string,
  caret: number,
  setText: (text: string) => void,
  setCaret: (caret: number) => void,
  /** No query while true: dictated words are not a `[[` query until the person types (ADR-0127). */
  paused = false,
  /** Takes the pick instead of the text (Home's pills, plan E3). */
  onPick?: (item: RefPick) => void,
): {
  /** The `<ul>` to render above the box (position it in a `relative` parent), or `null`. */
  list: ReactNode;
  aria: PickerAria;
  /** Whether the list is open: Enter belongs to it. */
  open: boolean;
  onKeyDown: (event: KeyboardEvent<HTMLTextAreaElement>) => boolean;
} {
  const services = useEditorServices();
  const listboxId = useId();
  const query = paused ? undefined : OPEN_REF.exec(text.slice(0, caret))?.[1];
  const [found, setFound] = useState<{ query: string; items: Suggestion[]; active: number }>();
  const picker = found && query !== undefined && found.query === query ? found : undefined;
  useEffect(() => {
    if (query === undefined) return;
    const controller = new AbortController();
    services
      .searchRefs(query, controller.signal)
      .then((items) => {
        setFound({ query, items: [...items], active: 0 });
      })
      .catch(() => undefined);
    return () => {
      controller.abort();
    };
  }, [query, services]);

  const pick = (item: Suggestion): void => {
    const before = text.slice(0, caret).replace(OPEN_REF, onPick ? '' : `[[${item.ref}]] `);
    onPick?.(item);
    setText(before + text.slice(caret));
    setCaret(before.length);
    setFound(undefined);
    area.current?.focus();
  };

  const listing = picker && picker.items.length > 0 ? picker : undefined;
  const list = listing ? (
    <ul
      role="listbox"
      id={listboxId}
      aria-label="References"
      className="absolute right-0 bottom-full left-0 z-20 mb-1 max-h-56 overflow-y-auto rounded-md border border-line-2 bg-surface p-1 shadow-md"
    >
      {listing.items.map((item, i) => (
        <li
          key={item.ref}
          id={`${listboxId}-${String(i)}`}
          role="option"
          aria-selected={i === listing.active}
          className={`flex cursor-pointer items-center gap-2 rounded-sm px-2 py-1 text-md ${
            i === listing.active ? 'bg-hover' : ''
          }`}
          onMouseDown={(event) => {
            event.preventDefault();
            pick(item);
          }}
        >
          <span className="font-mono text-xs text-fg-2">{item.ref}</span>
          <span className="truncate">{item.title}</span>
        </li>
      ))}
    </ul>
  ) : null;

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>): boolean => {
    if (!picker || picker.items.length === 0) return false;
    const { items, active } = picker;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const next = (active + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
      setFound({ ...picker, active: next });
      return true;
    }
    if (event.key === 'Enter' || event.key === 'Tab') {
      event.preventDefault();
      const item = items[active];
      if (item) pick(item);
      return true;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      setFound(undefined);
      return true;
    }
    return false;
  };

  return {
    list,
    aria: {
      'aria-autocomplete': 'list',
      'aria-controls': listing ? listboxId : undefined,
      'aria-activedescendant': listing ? `${listboxId}-${String(listing.active)}` : undefined,
    },
    open: listing !== undefined,
    onKeyDown,
  };
}
