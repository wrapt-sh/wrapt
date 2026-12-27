import type { SearchRowProps } from '@/shell/sdk';
import { Highlighted } from './components/format';

/** A board in the palette and on /search: the title with highlights, and the key. */
export default function BoardSearchRow({ item }: SearchRowProps) {
  return (
    <>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">
          <Highlighted text={item.title} ranges={item.highlights.title} />
        </span>
        {item.snippet !== undefined && item.snippet !== '' && (
          <span className="truncate text-sm text-fg-2">
            <Highlighted text={item.snippet} ranges={item.highlights.snippet} />
          </span>
        )}
      </span>
      <span className="shrink-0 font-mono text-xs text-fg-2">{item.ref}</span>
    </>
  );
}
