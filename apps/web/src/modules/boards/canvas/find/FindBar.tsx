import { searchItems } from '@wrapt/board-engine';
import { Button, Icon } from '@wrapt/ui';
import { ChevronDown, Search, X } from 'lucide-react';
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
} from 'react';
import type { BoardUi } from '../board-ui';
import { focusItem } from '../focus-item';
import { useStoreChange } from '../store-hooks';
import { cardFaceResolver, onCardFaceResolverChange } from './card-face';
import { findLabel, stepIndex } from './find-model';
import { TagChips } from './tag-chips';

const ICON_BUTTON = 'size-6 min-w-0 text-fg-2 hover:text-fg disabled:opacity-35';

function useOpen(ui: BoardUi): boolean {
  return useSyncExternalStore(ui.find.subscribe, ui.find.get, ui.find.get);
}

/** Bumps when the card display resolver changes, so the hits are computed again. */
function useResolverRevision(): number {
  const [revision, setRevision] = useState(0);
  useEffect(
    () =>
      onCardFaceResolverChange(() => {
        setRevision((value) => value + 1);
      }),
    [],
  );
  return revision;
}

/**
 * Find on board (`Cmd+F`, BRD-FR-72): a bar over the canvas that searches the live document (item
 * text, card and frame titles, card refs, connector labels). Typing jumps to the first hit; Enter
 * and Shift+Enter go to the next and previous one, wrapping, zooming to the item and selecting it.
 * Esc closes the bar and returns focus to the canvas. It works in read-only mode too: finding
 * edits nothing. A card is searched only through the card display projection (`card-face.ts`),
 * so a denied or unresolved card is never matched.
 */
export function FindBar({ ui }: { ui: BoardUi }) {
  return useOpen(ui) ? <OpenFindBar ui={ui} /> : null;
}

function OpenFindBar({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState('');
  const [index, setIndex] = useState(0);
  const revision = useStoreChange(store, 'doc');
  const resolverRevision = useResolverRevision();
  const hits = useMemo(
    () => searchItems(store.sortedItems(), query, cardFaceResolver),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the revisions are the change counters of the document and of the resolver
    [store, query, revision, resolverRevision],
  );
  const active = hits.length === 0 ? 0 : Math.min(index, hits.length - 1);

  useEffect(() => {
    input.current?.focus();
    input.current?.select();
  }, []);

  const go = (position: number): void => {
    setIndex(position);
    const hit = hits[position];
    if (hit && !focusItem(ui, hit.id)) store.select([hit.id]);
  };
  const close = (): void => {
    // Closing the bar drops the tag filter, as the mockup does.
    ui.setTagFilter([]);
    ui.find.set(false);
    document
      .querySelector<HTMLElement>('[data-slot="board-canvas"]')
      ?.focus({ preventScroll: true });
  };
  const onKeyDown = (event: KeyboardEvent<HTMLElement>): void => {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      close();
    } else if (event.key === 'Enter') {
      event.preventDefault();
      if (hits.length > 0) go(stepIndex(active, hits.length, event.shiftKey ? -1 : 1));
    } else if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'f') {
      // The browser's own find must not open: Cmd+F in the bar selects the query again.
      event.preventDefault();
      input.current?.select();
    }
  };
  const label = findLabel(query, hits.length, active);

  return (
    <div
      data-bd-ui=""
      data-slot="find-bar"
      role="search"
      aria-label="Find on board"
      className="bd-find absolute top-3.5 left-1/2 z-[11] flex w-[min(420px,calc(100%-28px))] -translate-x-1/2 flex-col gap-2 rounded-lg border border-line bg-surface p-2 shadow-md"
    >
      <div className="bd-find-r flex items-center gap-1.5 text-fg-3">
        <Icon icon={Search} size={14} className="ml-1.5 text-fg-3" />
        <input
          ref={input}
          type="text"
          value={query}
          aria-label="Find on board"
          placeholder="Find on board"
          autoComplete="off"
          spellCheck={false}
          className="bd-fi h-7 min-w-0 flex-1 bg-transparent px-1 text-md text-fg outline-none placeholder:text-fg-3"
          onKeyDown={onKeyDown}
          onChange={(event) => {
            const next = event.target.value;
            setQuery(next);
            setIndex(0);
            const first = searchItems(store.sortedItems(), next, cardFaceResolver)[0];
            if (first && !focusItem(ui, first.id)) store.select([first.id]);
          }}
        />
        <span
          role="status"
          aria-live="polite"
          data-slot="find-count"
          className="min-w-14 text-right text-sm whitespace-nowrap text-fg-3 tabular-nums"
        >
          {label}
        </span>
        <Button
          variant="ghost"
          size="icon-sm"
          className={ICON_BUTTON}
          aria-label="Previous result"
          title="Previous (⇧↵)"
          disabled={hits.length === 0}
          onClick={() => {
            go(stepIndex(active, hits.length, -1));
          }}
        >
          <Icon icon={ChevronDown} size={14} className="rotate-180" />
        </Button>
        <Button
          variant="ghost"
          size="icon-sm"
          className={ICON_BUTTON}
          aria-label="Next result"
          title="Next (↵)"
          disabled={hits.length === 0}
          onClick={() => {
            go(stepIndex(active, hits.length, 1));
          }}
        >
          <Icon icon={ChevronDown} size={14} />
        </Button>
        <Button
          variant="ghost"
          size="icon-sm"
          className={ICON_BUTTON}
          aria-label="Close find"
          title="Close (Esc)"
          onClick={close}
        >
          <Icon icon={X} size={14} />
        </Button>
      </div>
      <TagChips ui={ui} />
    </div>
  );
}
