import type { DocMark, DocNode } from './types.ts';

/**
 * A seeded generator of documents over the whole schema, for the round-trip property test.
 * Written here (no dependency): a PRNG plus recursive builders. `generateDoc(rng, 'raw')` makes
 * documents anywhere in the schema (empty paragraphs, edge spaces, merged cells, ...);
 * the test passes them through `canonicalizeDoc` to get documents in the canonical domain.
 */

export type Rng = () => number;

/** mulberry32 */
export function createRng(seed: number): Rng {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const int = (rng: Rng, n: number): number => Math.floor(rng() * n);
const pick = <T>(rng: Rng, list: readonly T[]): T => list[int(rng, list.length)] as T;
const chance = (rng: Rng, p: number): boolean => rng() < p;

const WORDS = [
  'alpha',
  'beta',
  'Gamma',
  'delta1',
  'x',
  'q',
  '2024',
  'é',
  '日本語',
  'naïve',
  'a_b',
  'snake_case',
  'foo-bar',
  'a.b',
  "it's",
  'ok',
  'Zed',
  '7',
];
const PUNCT = [',', '.', ';', ':', '(', ')', '"', "'", '?', '!', '/', '%', '+', '-', '$'];
const SYNTAX = [
  '~',
  '~~',
  '~x~',
  '~~x~~',
  '==',
  '=',
  '==x==',
  '===',
  'https://wrapt.example',
  'http://x.example/a_b',
  'www.wrapt.example',
  'maya@wrapt.example',
  '@maya',
  '@a.b',
  '@',
  'a@b',
  '@@x',
  '[[T-1]]',
  '[[T-1|x]]',
  '[x]',
  '[x](y)',
  '![i](u)',
  '<u>',
  '</u>',
  '<u>x</u>',
  '<p>x</p>',
  '<br>',
  '<br/>',
  '<!-- c -->',
  '<!-- id:abc -->',
  '&amp;',
  '&#35;',
  '&',
  '\\',
  '\\*',
  '*',
  '**',
  '_',
  '__',
  '_x_',
  '`',
  '``',
  '```',
  '~~~',
  '#',
  '# h',
  '##',
  '>',
  '> q',
  '-',
  '- x',
  '+',
  '+ x',
  '1.',
  '1. x',
  '2)',
  '1) x',
  '|',
  '| x |',
  '---',
  '***',
  '___',
  '===',
  '--- | ---',
  ':--- | ---',
  '* * *',
  '<details>',
  '</details>',
  '<summary>',
  '[!NOTE]',
  '[^1]',
  '$x$',
  '!',
  '![',
  '<',
  '<a',
  '</a>',
  '<?x',
  '<!x',
  'ftp://x.example',
  'HTTP://X.EXAMPLE',
  'mailto:a@b.example',
  'www.',
  'wwww.x',
  '@maya.',
  '@maya-x',
  ' ',
  '\t',
];
const HANDLES = ['maya', 'jo', 'a1', 'Jo.Lee', 'x_y-z', 'a'.repeat(39)];
const REFS = ['T-205', 'M-41@01:40', 'N-12', 'T-9#frag', 'P-3', 'D-77', 'gh:org.repo', 'T-1/c-2'];
const LABELS = [
  'the task',
  'east | west',
  'a*b*',
  'x_y_',
  '[b]',
  'back\\slash',
  '日本語',
  'a`b',
  'q"q',
  '#1',
  'a]',
  '  padded  ',
  '',
  'x]]y',
  'two\nlines',
];
const HREFS = [
  'https://wrapt.example/a',
  'https://wrapt.example/a_(b)',
  'https://wrapt.example/a b',
  'http://x.example/?q=1&r=2',
  '/notes/N-12',
  '/a(b',
  'mailto:maya@wrapt.example',
  'https://wrapt.example/x\\y',
  'harness-file:0190c5e0-aaaa-7bbb-8ccc-0123456789ab',
];
/** Hrefs with a pipe, offered inside table cells too. */
const PIPE_HREFS = [
  'https://wrapt.example/a|b',
  'https://wrapt.example/a b|c',
  '/notes/N-12?x=a|b',
  'https://wrapt.example/p\\|q',
  'mailto:maya|k@wrapt.example',
];
const UUIDS = ['0190c5e0-aaaa-7bbb-8ccc-0123456789ab', '0190c5e0-bbbb-7bbb-8ccc-0123456789cd'];
const LANGS = [null, 'js', 'rust', 'harness-view', 'c++', 'harness-embed', 'harness-subpage'];
const CODE_BITS = [
  'let x = 1;',
  '  indented',
  '\tTabbed',
  '',
  '   ',
  '```',
  '~~~',
  '`',
  '``',
  '| a | b |',
  '</details>',
  '# not a heading',
  '- not a list',
  '> quote',
  'T-205',
  'N-12',
  'not a ref',
  'trailing   ',
  '\\',
  '$',
  '<br>',
  '<u>x</u>',
  '&amp;',
  'é',
];

function words(rng: Rng, edge: 'alnum' | 'any'): string {
  const n = 1 + int(rng, 4);
  const parts: string[] = [];
  for (let i = 0; i < n; i++) {
    const kind = rng();
    if (kind < 0.55) parts.push(pick(rng, WORDS));
    else if (kind < 0.85) parts.push(pick(rng, SYNTAX));
    else parts.push(pick(rng, PUNCT));
  }
  let out = '';
  parts.forEach((part, i) => {
    out += i > 0 && chance(rng, 0.7) ? ' ' : '';
    out += part;
  });
  if (edge === 'alnum') {
    // marked ranges start and end on a letter or digit (word-aligned), as people mark text
    out = `${pick(
      rng,
      WORDS.filter((w) => /^\w/.test(w)),
    )} ${out} ${pick(
      rng,
      WORDS.filter((w) => /\w$/.test(w)),
    )}`;
    if (chance(rng, 0.4)) out = out.replace(/ +/g, ' ');
  } else {
    if (chance(rng, 0.2)) out = ` ${out}`;
    if (chance(rng, 0.2)) out = `${out} `;
  }
  return out;
}

const MARKS = ['bold', 'italic', 'underline', 'strike', 'highlight'] as const;

function marks(rng: Rng, allowCode: boolean, hrefs: readonly string[] = HREFS): DocMark[] {
  const out: DocMark[] = [];
  if (chance(rng, 0.12)) out.push({ type: 'link', attrs: { href: pick(rng, hrefs) } });
  for (const m of MARKS) if (chance(rng, 0.14)) out.push({ type: m });
  if (allowCode && chance(rng, 0.15)) out.push({ type: 'code' });
  return out;
}

function inline(rng: Rng, options: { cell?: boolean; max?: number } = {}): DocNode[] {
  const nodes: DocNode[] = [];
  const count = int(rng, (options.max ?? 5) + 1);
  for (let i = 0; i < count; i++) {
    const kind = rng();
    let m = marks(rng, true, options.cell === true ? [...HREFS, ...PIPE_HREFS] : HREFS);
    const isCode = m.some((x) => x.type === 'code');
    // CommonMark flanking rules: `**`, `*` and `~~` open only before a word character (or after
    // a space), so code spans, chips and mentions never carry them; plain text does
    if (isCode || kind >= 0.62) m = m.filter((x) => !['bold', 'italic', 'strike'].includes(x.type));
    // strike with bold or italic cannot touch the text on both sides: one delimiter is outermost
    if (
      m.some((x) => x.type === 'strike') &&
      m.some((x) => x.type === 'bold' || x.type === 'italic')
    )
      m = m.filter((x) => x.type !== 'strike');
    if (kind < 0.62) {
      let value: string;
      if (isCode) {
        value = Array.from({ length: 1 + int(rng, 3) }, () =>
          pick(rng, [...WORDS, ...SYNTAX, ' ', '  ', '`', '``', 'a`b', '|']),
        ).join(chance(rng, 0.5) ? ' ' : '');
        if (chance(rng, 0.3)) value = ` ${value}`;
        if (chance(rng, 0.3)) value = `${value} `;
        if (value === '') value = 'x';
      } else {
        value = words(rng, m.length > 0 ? 'alnum' : 'any');
      }
      if (/^\s+$/.test(value) && !isCode) value = 'w';
      // autolink-shaped link text
      const link = m.find((x) => x.type === 'link');
      if (link !== undefined && !isCode && chance(rng, 0.4)) {
        const href = String(link.attrs?.['href']);
        value = href.startsWith('mailto:') && chance(rng, 0.5) ? href.slice(7) : href;
      }
      if (!/^[\p{L}\p{N}].*[\p{L}\p{N}]$/su.test(value))
        m = m.filter((x) => !['bold', 'italic', 'strike'].includes(x.type));
      nodes.push({ type: 'text', text: value, marks: m });
    } else if (kind < 0.72) {
      const label = pick(rng, [...LABELS, undefined, undefined, undefined]);
      nodes.push({
        type: 'entityRef',
        attrs: { ref: pick(rng, REFS), ...(label === undefined ? {} : { label }) },
        marks: m.filter((x) => x.type !== 'code'),
      });
    } else if (kind < 0.8) {
      nodes.push({
        type: 'mention',
        attrs: { handle: pick(rng, HANDLES) },
        marks: m.filter((x) => x.type !== 'code'),
      });
    } else if (kind < 0.88 && i > 0) {
      nodes.push({ type: 'hardBreak' });
    } else if (kind < 0.9) {
      // a text with a line break inside, reachable only through JSON
      nodes.push({ type: 'text', text: `${pick(rng, WORDS)}\n${pick(rng, WORDS)}`, marks: m });
    } else {
      nodes.push({ type: 'text', text: pick(rng, SYNTAX), marks: [] });
    }
  }
  return nodes;
}

const textBlock = (rng: Rng, type: 'paragraph' | 'heading'): DocNode => {
  const content = inline(rng);
  return {
    type,
    ...(type === 'heading' ? { attrs: { level: 1 + int(rng, 5) } } : {}),
    ...(content.length > 0 || chance(rng, 0.5) ? { content } : {}),
  };
};

function codeBlock(rng: Rng): DocNode {
  const lines = Array.from({ length: int(rng, 5) }, () => pick(rng, CODE_BITS));
  let value = lines.join('\n');
  if (chance(rng, 0.2)) value += '\n';
  if (chance(rng, 0.1)) value = `\n${value}`;
  const language = pick(rng, LANGS);
  return {
    type: 'codeBlock',
    ...(language === null ? {} : { attrs: { language } }),
    ...(value === '' ? {} : { content: [{ type: 'text', text: value }] }),
  };
}

function table(rng: Rng): DocNode {
  const cols = 1 + int(rng, 3);
  const rowCount = 1 + int(rng, 3);
  const rows: DocNode[] = [];
  for (let r = 0; r < rowCount; r++) {
    const width = chance(rng, 0.15) ? 1 + int(rng, 4) : cols;
    const cells: DocNode[] = [];
    for (let c = 0; c < width; c++) {
      const attrs: Record<string, unknown> = {};
      if (chance(rng, 0.3)) attrs['align'] = pick(rng, ['left', 'center', 'right']);
      if (chance(rng, 0.08)) attrs['colspan'] = 2;
      if (chance(rng, 0.05)) attrs['rowspan'] = 2;
      const content = inline(rng, { cell: true, max: 3 });
      cells.push({
        type: r === 0 || chance(rng, 0.05) ? 'tableHeader' : 'tableCell',
        attrs,
        content: [{ type: 'paragraph', ...(content.length > 0 ? { content } : {}) }],
      });
    }
    rows.push({ type: 'tableRow', content: cells });
  }
  return { type: 'table', content: rows };
}

function block(rng: Rng, depth: number): DocNode {
  const kind = rng();
  const nest = depth < 3;
  if (kind < 0.3) return textBlock(rng, 'paragraph');
  if (kind < 0.38) return textBlock(rng, 'heading');
  if (kind < 0.46) return codeBlock(rng);
  if (kind < 0.5) return { type: 'horizontalRule' };
  if (kind < 0.56 && nest) return { type: 'blockquote', content: blocks(rng, depth + 1) };
  if (kind < 0.62 && nest)
    return {
      type: 'callout',
      attrs: { variant: pick(rng, ['info', 'success', 'warning', 'danger']) },
      content: blocks(rng, depth + 1),
    };
  if (kind < 0.76 && nest) {
    const type = pick(rng, ['bulletList', 'orderedList', 'taskList'] as const);
    const items = Array.from({ length: 1 + int(rng, 3) }, () => ({
      type: type === 'taskList' ? 'taskItem' : 'listItem',
      ...(type === 'taskList' && chance(rng, 0.4) ? { attrs: { checked: true } } : {}),
      content: [textBlock(rng, 'paragraph'), ...(chance(rng, 0.4) ? blocks(rng, depth + 1) : [])],
    }));
    return {
      type,
      ...(type === 'orderedList' && chance(rng, 0.4) ? { attrs: { start: int(rng, 120) } } : {}),
      content: items,
    };
  }
  if (kind < 0.82) return table(rng);
  if (kind < 0.88 && nest) {
    const summary = pick(rng, [
      'Title',
      'A & B <c>',
      '</summary>',
      'x  y',
      '',
      '&amp;',
      '**not bold**',
    ]);
    return {
      type: 'details',
      content: [
        {
          type: 'detailsSummary',
          ...(summary === '' ? {} : { content: [{ type: 'text', text: summary }] }),
        },
        { type: 'detailsContent', content: blocks(rng, depth + 1) },
      ],
    };
  }
  if (kind < 0.91) return { type: 'entityCard', attrs: { ref: pick(rng, [...REFS, 'bad ref']) } };
  if (kind < 0.94)
    return { type: 'childPage', attrs: { note_id: pick(rng, ['N-12', 'N-9', 'T-5', 'n-3']) } };
  if (kind < 0.97)
    return {
      type: 'harnessImage',
      attrs: {
        file_id: pick(rng, UUIDS),
        ...(chance(rng, 0.6) ? { alt: pick(rng, ['A cat', 'a*b]', '', 'q"q', 'x\ny']) } : {}),
        ...(chance(rng, 0.4) ? { caption: pick(rng, ['The "cat"', 'back\\slash', 'plain']) } : {}),
        ...(chance(rng, 0.3) ? { width: 320 } : {}),
      },
    };
  return {
    type: 'harnessFile',
    attrs: {
      file_id: pick(rng, UUIDS),
      name: pick(rng, ['report.pdf', 'a [b].txt', 'x_y*z', 'two\nlines']),
      ...(chance(rng, 0.5) ? { size: 1024 } : {}),
    },
  };
}

function blocks(rng: Rng, depth: number): DocNode[] {
  return Array.from({ length: 1 + int(rng, depth === 0 ? 5 : 3) }, () => block(rng, depth));
}

/** A valid document anywhere in the schema (most are outside the canonical domain). */
export function generateDoc(rng: Rng): DocNode {
  return { type: 'doc', content: blocks(rng, 0) };
}
