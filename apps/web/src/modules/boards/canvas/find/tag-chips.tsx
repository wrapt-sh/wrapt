import { collectTags } from '@wrapt/board-engine';
import { useMemo } from 'react';
import type { BoardUi } from '../board-ui';
import { useStoreChange } from '../store-hooks';
import { useTagFilter } from '../ui-hooks';

const TAG =
  'tag bd-ftag inline-flex h-[18px] cursor-pointer items-center rounded bg-sunken px-1.5 text-[11px] font-medium text-fg-2 hover:text-fg aria-pressed:bg-accent-soft aria-pressed:text-accent-ink aria-pressed:shadow-[inset_0_0_0_1px_var(--accent)]';

/**
 * The tag row of the find bar (mockup `.bd-find-t`): every tag on the board as a chip. Choosing
 * chips dims the items that carry none of them, and the choice is the `?tag=` search param;
 * Clear drops the filter. A board with no tags says so.
 */
export function TagChips({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  const revision = useStoreChange(store, 'doc');
  const selected = useTagFilter(ui);
  const all = useMemo(
    () => collectTags(store.sortedItems()),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the revision is the change counter of the document
    [store, revision],
  );
  // A tag in the URL that no item carries stays listed, so the filter can be switched off.
  const listed = useMemo(() => {
    const known = new Set(all.map((entry) => entry.tag.toLowerCase()));
    const extra = selected.filter((tag) => !known.has(tag.toLowerCase()));
    return [...all.map((entry) => entry.tag), ...extra];
  }, [all, selected]);
  return (
    <div data-slot="find-tags" className="bd-find-t flex flex-wrap items-center gap-1">
      {listed.length === 0 ? (
        <span className="text-[12px] text-fg-3">No tags on this board yet</span>
      ) : (
        listed.map((tag) => (
          <button
            key={tag}
            type="button"
            aria-pressed={selected.some((entry) => entry.toLowerCase() === tag.toLowerCase())}
            className={TAG}
            onClick={() => {
              ui.toggleTagFilter(tag);
            }}
          >
            {tag}
          </button>
        ))
      )}
      {selected.length > 0 && (
        <button
          type="button"
          className="ml-1 h-6 cursor-pointer rounded-md px-2 text-[12px] text-fg-2 hover:bg-hover hover:text-fg"
          onClick={() => {
            ui.setTagFilter([]);
          }}
        >
          Clear
        </button>
      )}
    </div>
  );
}
