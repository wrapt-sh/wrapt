/**
 * The mask marked applies before it looks for emphasis (`blockSkip`): links, code spans and HTML
 * tags are replaced by placeholders so that a `*` or `~` inside them does not count. marked's
 * regex has three gaps that matter for exact round trips, and this scanner closes them:
 *  - a code span whose text holds backticks (``` ``a`b`` ```) is not masked, so its inner backticks
 *    pair with ones outside and hide the emphasis in between;
 *  - a `[[ref|label]]` chip is free text (a label can hold a backtick) and is masked as a unit;
 *  - a link with a `<…>` destination is masked up to its own `)`, not up to a later one;
 *  - HTML is literal text in this dialect, so `<…>` is masked only when it is an autolink; marked's
 *    tag pattern would mask from a `<` to any later `>` and hide the emphasis in between.
 * Links are marked's own pattern, tried at the same positions.
 */

const CHIP = /\[\[[^\]\n]*\]\]/y;
// a link with a `<…>` destination (a code span in the label has no backticks inside)
const ANGLE_LINK =
  /\[(?:[^[\]\x60\\]|\\[\s\S]|\x60[^\x60]*\x60)*?\]\(\s*<(?:\\.|[^<>\\\n])*>(?:\s+(?:"[^"\n]*"|'[^'\n]*'))?\s*\)/y;

// `<https://wrapt.example/a>` and `<maya@wrapt.example>`
const AUTOLINK =
  // eslint-disable-next-line no-control-regex
  /<(?:[a-zA-Z][a-zA-Z0-9+.-]{1,31}:[^\s\x00-\x1f<>]*|[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+)>/y;

/** The index after the code span that opens at `at`, or -1. */
function codeSpanEnd(src: string, at: number): { run: number; end: number } {
  let run = 1;
  while (src[at + run] === '`') run++;
  let j = at + run;
  while (j < src.length) {
    const next = src.indexOf('`', j);
    if (next === -1) return { run, end: -1 };
    let end = next;
    while (src[end] === '`') end++;
    if (end - next === run) return { run, end };
    j = end;
  }
  return { run, end: -1 };
}

/** A drop-in for the `blockSkip` regex: it only has to offer `exec` and `lastIndex`. */
export function createSkipScanner(base: RegExp) {
  const sticky = new RegExp(base.source, 'y');
  return {
    lastIndex: 0,
    exec(src: string): RegExpExecArray | null {
      for (let i = this.lastIndex; i < src.length; i++) {
        const ch = src[i] as string;
        let end = -1;
        if (ch === '`') {
          const span = codeSpanEnd(src, i);
          if (span.end === -1) {
            i += span.run - 1;
            continue;
          }
          end = span.end;
        } else if (ch === '[' || ch === '<') {
          for (const pattern of ch === '<' ? [AUTOLINK] : [CHIP, ANGLE_LINK]) {
            pattern.lastIndex = i;
            const m = pattern.exec(src);
            if (m !== null) {
              end = i + m[0].length;
              break;
            }
          }
        }
        if (end !== -1) {
          this.lastIndex = end;
          return Object.assign([src.slice(i, end)], {
            index: i,
            input: src,
            groups: undefined,
          }) as unknown as RegExpExecArray;
        }
        if (ch === '[') {
          sticky.lastIndex = i;
          const m = sticky.exec(src);
          if (m !== null && m[0].length > 0) {
            this.lastIndex = sticky.lastIndex;
            return m;
          }
        }
      }
      this.lastIndex = 0;
      return null;
    },
  };
}
