import type { ReactNode } from 'react';

/** The lists of Home's row of words (mockup `vHome` `lists`). */
export type ListKey = 'needs' | 'jump' | 'live' | 'setup';

export interface Word {
  key: ListKey;
  label: string;
  /** What stands after the label: a count, "2 of 5"; nothing while it is not known. */
  count: string | number | undefined;
  /** The dot before the label: red for a `bad` item, green while something runs. */
  dot: 'bad' | 'good' | null;
  /** The list it opens. */
  list: () => ReactNode;
}

/**
 * The bottom of Home (mockup `.lp-low`; PRD-00 SHL-FR-140, Home Focus plan D3): the open list as a
 * card, if one is, over the row of words. A word opens its list; one list is open at a time; the
 * same word closes it. Each word says how many: "Needs you 7", "Live now 3".
 */
export function HomeLow({
  words,
  open,
  onToggle,
}: {
  words: readonly Word[];
  open: ListKey | null;
  onToggle: (key: ListKey) => void;
}) {
  const shown = words.find((w) => w.key === open);
  return (
    <div className="lp-low">
      {shown ? (
        <section className="panel lp-fold" id="lp-fold" aria-label={shown.label}>
          {shown.list()}
        </section>
      ) : null}
      <div className="lp-words">
        {words.map((word) => (
          <button
            key={word.key}
            type="button"
            className="lp-word"
            id={`lp-w-${word.key}`}
            data-word={word.key}
            aria-expanded={open === word.key}
            aria-controls="lp-fold"
            onClick={() => {
              onToggle(word.key);
            }}
          >
            {word.dot ? (
              <span aria-hidden="true" data-word-dot={word.dot} className={`lp-dot ${word.dot}`} />
            ) : null}
            {word.label}
            {/* A space for the name ("Needs you 7"); the flex row drops it from the layout. */}
            {word.count === undefined ? null : (
              <>
                {' '}
                <span className="lp-n">{word.count}</span>
              </>
            )}
          </button>
        ))}
      </div>
    </div>
  );
}
