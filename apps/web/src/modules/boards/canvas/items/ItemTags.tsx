import { readTags, type BoardItem } from '@wrapt/board-engine';

const TAG =
  'tag inline-flex h-[18px] items-center rounded bg-sunken px-1.5 text-[11px] font-medium';

/** The tag chips of an item (mockup `.bi-tags`): at the foot of a sticky; nothing without tags. */
export function ItemTags({ item }: { item: BoardItem }) {
  const tags = readTags(item.d);
  if (tags.length === 0) return null;
  return (
    <div
      data-slot="item-tags"
      className="bi-tags absolute right-2.5 bottom-2 left-2.5 flex flex-wrap gap-1"
    >
      {tags.map((tag) => (
        <span key={tag} className={`${TAG} bg-white/60 text-inherit shadow-none`}>
          {tag}
        </span>
      ))}
    </div>
  );
}
