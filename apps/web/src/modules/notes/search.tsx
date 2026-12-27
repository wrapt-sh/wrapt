import type { SearchRowProps } from '@/shell/sdk';
import { Highlighted } from './components/format';

/**
 * A note in the palette and on /search: the title and snippet with highlights, the section
 * heading when the hit is a section of the page, and the key.
 */
export default function NoteSearchRow({ item }: SearchRowProps) {
  return (
    <>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">
          <Highlighted text={item.title} ranges={item.highlights.title} />
        </span>
        {item.subtitle !== undefined && item.subtitle !== '' && (
          <span data-slot="section" className="truncate text-sm text-fg-2">
            {item.subtitle}
          </span>
        )}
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
