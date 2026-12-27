import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { usePeopleLookup } from '@/shell/sdk';
import type { BoardUi } from '../board-ui';
import { focusItem } from '../focus-item';
import { useStoreChange } from '../store-hooks';
import { RemoteChangeAnnouncer, type PersonName } from './announcer';
import { listEntries, selectionMessage, type ItemEntry } from './names';

/** The canvas element the list hands focus to (`Canvas` renders it with this id). */
export const CANVAS_ID = 'bd-cv';
/** The instructions the canvas and the list are described by. */
export const INSTRUCTIONS_ID = 'bd-a11y-help';
const LISTBOX_ID = 'bd-a11y-items';

const optionId = (id: string): string => `bd-a11y-opt-${id}`;

const INSTRUCTIONS =
  'Board canvas. Tab to the item list and use the arrow keys to browse the items, Home and End to ' +
  'jump. Enter or Space selects an item and moves focus to the canvas, where the arrow keys nudge ' +
  'it and Enter edits its text. Escape returns to the item list.';

/** Whether a key press carries a modifier that belongs to a shortcut, not to the list. */
function chorded(event: { metaKey: boolean; ctrlKey: boolean; altKey: boolean }): boolean {
  return event.metaKey || event.ctrlKey || event.altKey;
}

/**
 * The hidden item list and the live region of the board (PRD-11 accessibility). The list is a
 * roving `listbox` built from the document, so it names every item, in both render modes and for
 * items the viewport culls. It has two modes. Browse: the list has focus, the arrow keys move the
 * active option (`aria-activedescendant`), Home and End jump, Enter or Space selects the option,
 * brings it into view and hands focus to the canvas. Manipulate: the canvas has focus and the board's own keys work
 * (arrows nudge, Enter edits); Escape returns focus to the list at the same item. The list takes
 * a key only while it has focus, and then only the keys of browsing.
 */
export function ItemList({
  ui,
  announce,
}: {
  ui: BoardUi;
  /** Receives the sentence for the person's own selection. */
  announce: (message: string) => void;
}) {
  const store = ui.session.store;
  const revision = useStoreChange(store, 'doc');
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `revision` is the document's change counter
  const entries = useMemo(() => listEntries(store.sortedItems()), [store, revision]);
  useStoreChange(store, 'selection');
  const selection = store.selection;
  const selected = useMemo(() => new Set(selection), [selection]);
  const listRef = useRef<HTMLDivElement>(null);
  // The active option follows the selection (a click on the canvas, Select all, a find result).
  // Moving with the arrow keys is remembered together with the selection it was made under, so a
  // later selection change takes over again; it is derived, never copied into state on render.
  const first = selection[0];
  const [manual, setManual] = useState<{ under: string | undefined; id: string } | undefined>();
  const active = manual?.under === first && manual ? manual.id : (first ?? manual?.id);
  const setActive = useCallback(
    (id: string): void => {
      setManual({ under: store.selection[0], id });
    },
    [store],
  );

  // The person's own selection is announced; the first value is what the board opened with.
  const spoken = useRef<readonly string[] | null>(null);
  const entriesRef = useRef(entries);
  useEffect(() => {
    entriesRef.current = entries;
  });
  useEffect(() => {
    const previous = spoken.current;
    spoken.current = selection;
    if (previous === null) return;
    if (previous.length === selection.length && previous.every((id, i) => id === selection[i])) {
      return;
    }
    announce(selectionMessage(selection, entriesRef.current));
  }, [selection, announce]);

  // The option the list shows as active: the remembered one while it exists, else the first.
  const current: ItemEntry | undefined = entries.find((entry) => entry.id === active) ?? entries[0];

  const focusCanvas = useCallback(() => {
    document.getElementById(CANVAS_ID)?.focus({ preventScroll: true });
  }, []);

  // Manipulate mode: Escape on the canvas itself (not in a text editor) returns to the list.
  useEffect(() => {
    const canvas = document.getElementById(CANVAS_ID);
    if (!canvas) return;
    const onKeyDown = (event: globalThis.KeyboardEvent): void => {
      if (event.key !== 'Escape' || event.target !== canvas || chorded(event)) return;
      if (ui.state.get().editingId !== null || store.selection.length === 0) return;
      const id = store.selection[0];
      if (id !== undefined) setActive(id);
      listRef.current?.focus({ preventScroll: true });
    };
    canvas.addEventListener('keydown', onKeyDown);
    return () => {
      canvas.removeEventListener('keydown', onKeyDown);
    };
  }, [ui, store, setActive]);

  const move = (to: number): void => {
    const target = entries[Math.max(0, Math.min(entries.length - 1, to))];
    if (target) setActive(target.id);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    if (chorded(event) || event.target !== event.currentTarget) return;
    const at = current ? entries.indexOf(current) : 0;
    switch (event.key) {
      case 'ArrowDown':
        move(at + 1);
        break;
      case 'ArrowUp':
        move(at - 1);
        break;
      case 'Home':
        move(0);
        break;
      case 'End':
        move(entries.length - 1);
        break;
      // Sideways keys do nothing here; taking them keeps a nudge from reaching the board.
      case 'ArrowLeft':
      case 'ArrowRight':
        break;
      case 'Enter':
      case ' ':
        if (current) {
          // Bring the item into view first (the viewport changes, as for Find and Outline): an item
          // offscreen or drawn on the low-zoom canvas has no text editor, so Enter could not edit it.
          if (!focusItem(ui, current.id)) store.select([current.id]);
          focusCanvas();
        }
        break;
      default:
        return;
    }
    // Taken: the shell's registry skips an event that is already handled.
    event.preventDefault();
  };

  if (entries.length === 0) return null;
  return (
    <div
      ref={listRef}
      id={LISTBOX_ID}
      role="listbox"
      aria-label="Board items"
      aria-describedby={INSTRUCTIONS_ID}
      aria-orientation="vertical"
      aria-activedescendant={current ? optionId(current.id) : undefined}
      tabIndex={0}
      className="sr-only"
      onKeyDown={onKeyDown}
    >
      {entries.map((entry) => (
        <div
          key={entry.id}
          id={optionId(entry.id)}
          role="option"
          aria-selected={selected.has(entry.id)}
          aria-label={entry.label}
          aria-posinset={entry.index}
          aria-setsize={entry.total}
          data-item={entry.id}
        />
      ))}
    </div>
  );
}

/** Removes a leading `user:` so the id reads like the directory's. */
function bare(id: string): string {
  return id.replace(/^user:/, '');
}

/**
 * Mounts the board's accessibility layer beside the canvas: the instructions the canvas is
 * described by, the item list, and the polite live region. `synced` starts the remote
 * announcements (what the first sync brings is not news).
 */
export function BoardA11y({ ui, synced }: { ui: BoardUi; synced: boolean }) {
  const store = ui.session.store;
  const revision = useStoreChange(store, 'doc');
  // The creators of the items, to name a creation; a person who does not resolve stays unnamed.
  const creators = useMemo(
    () => [...new Set(store.sortedItems().map((item) => bare(item.by)))],
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `revision` is the document's change counter
    [store, revision],
  );
  const { people } = usePeopleLookup(creators);
  const personName = useCallback<PersonName>((id) => people.get(bare(id))?.display_name, [people]);
  return <BoardSemantics ui={ui} synced={synced} personName={personName} />;
}

/** The accessibility layer, given how to name a person (the screen resolves it from the directory). */
export function BoardSemantics({
  ui,
  synced,
  personName,
}: {
  ui: BoardUi;
  synced: boolean;
  personName: PersonName;
}) {
  const [message, setMessage] = useState('');
  const toggle = useRef(false);
  const announce = useCallback((next: string) => {
    // The same sentence twice is still two announcements: a trailing no-break space changes the text.
    toggle.current = !toggle.current;
    setMessage(toggle.current ? next : `${next}\u00a0`);
  }, []);
  const nameRef = useRef(personName);
  useEffect(() => {
    nameRef.current = personName;
  });
  const store = ui.session.store;
  useEffect(() => {
    if (!synced) return;
    const announcer = new RemoteChangeAnnouncer(store, {
      emit: announce,
      personName: (id) => nameRef.current(id),
    });
    announcer.start();
    return () => {
      announcer.stop();
    };
  }, [store, synced, announce]);
  return (
    <>
      <p id={INSTRUCTIONS_ID} className="sr-only">
        {INSTRUCTIONS}
      </p>
      <ItemList ui={ui} announce={announce} />
      <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
        {message}
      </div>
    </>
  );
}
