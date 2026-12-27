import { Fragment } from 'react';
import { highlightParts } from '../format';

/** `text` with the parts that match a search term marked (the mockup's `hlText` and `.hl`). */
export function Highlight({ text, terms }: { text: string; terms: readonly string[] }) {
  return (
    <>
      {highlightParts(text, terms).map((part, i) =>
        part.hit ? (
          <mark key={i} className="rounded-[2px] bg-s4/40 px-px text-fg">
            {part.text}
          </mark>
        ) : (
          <Fragment key={i}>{part.text}</Fragment>
        ),
      )}
    </>
  );
}
