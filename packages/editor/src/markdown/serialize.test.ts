import { describe, expect, it } from 'vitest';
import { parseMarkdown } from './parse.ts';
import { normalizeMarkdown } from './index.ts';
import { serializeMarkdown } from './serialize.ts';
import { doc, link, node, p, text } from './test-utils.ts';
import type { DocNode } from './types.ts';

/** Each canonical rule and each escaping rule of plan 4.3, on hand-built documents. */
const md = (d: DocNode) => serializeMarkdown(d);
/** The Markdown of one paragraph's content, without the final newline. */
const line = (...content: DocNode[]) => md(doc(p(...content))).replace(/\n$/, '');
/** Unmarked text must come back as the same unmarked text. */
const roundTrips = (value: string) => {
  const d = doc(p(text(value)));
  const out = md(d);
  expect(parseMarkdown(out), `${JSON.stringify(value)} -> ${JSON.stringify(out)}`).toEqual(d);
  return out;
};
const mention = (handle: string) => ({ type: 'mention', attrs: { handle } });
const chip = (ref: string, label?: string) => ({
  type: 'entityRef',
  attrs: label === undefined ? { ref } : { ref, label },
});
const li = (...content: DocNode[]) => node('listItem', content);
const cell = (...content: DocNode[]) => node('tableCell', [p(...content)]);
const header = (align: string | null, ...content: DocNode[]) =>
  node('tableHeader', [p(...content)], align === null ? undefined : { align });

describe('blocks', () => {
  it('an empty document, or one empty paragraph, is the empty string', () => {
    expect(md(doc(p()))).toBe('');
  });

  it('blocks are separated by one blank line and the output ends with one newline', () => {
    expect(md(doc(p(text('a')), p(text('b')), node('horizontalRule')))).toBe('a\n\nb\n\n---\n');
  });

  it('headings are ATX; an empty heading is the bare marker; a trailing # run is escaped', () => {
    expect(md(doc(node('heading', [text('a')]), node('heading', [text('b')], { level: 2 })))).toBe(
      '# a\n\n## b\n',
    );
    expect(md(doc(node('heading', undefined, { level: 3 })))).toBe('###\n');
    expect(md(doc(node('heading', [text('C #')])))).toBe('# C \\#\n');
    expect(md(doc(node('heading', [text('#')])))).toBe('# \\#\n');
  });

  it('bullet, ordered and task lists, nested to the content column', () => {
    expect(
      md(
        doc(
          node('bulletList', [li(p(text('a')), node('bulletList', [li(p(text('b')))]))]),
          node('orderedList', [li(p(text('c'))), li(p(text('d')))], { start: 9 }),
          node('taskList', [
            node('taskItem', [p(text('e'))], { checked: true }),
            node('taskItem', [p()]),
          ]),
        ),
      ),
    ).toBe('- a\n\n  - b\n\n9. c\n10. d\n\n- [x] e\n- [ ]\n');
    expect(
      md(
        doc(
          node('orderedList', [li(p(text('a')), node('bulletList', [li(p(text('b')))]))], {
            start: 10,
          }),
        ),
      ),
    ).toBe('10. a\n\n    - b\n');
  });

  it('a list with an item of several blocks is loose: blank lines between items and blocks', () => {
    expect(md(doc(node('bulletList', [li(p(text('a')), p(text('b'))), li(p(text('c')))])))).toBe(
      '- a\n\n  b\n\n- c\n',
    );
  });

  it('an empty item is its bare marker; one that starts with a block follows on the next lines', () => {
    expect(md(doc(node('bulletList', [li(p()), li(p(text('a')))])))).toBe('-\n- a\n');
    expect(md(doc(node('bulletList', [li(p(), node('codeBlock', [text('x')]))])))).toBe(
      '-\n  ```\n  x\n  ```\n',
    );
    expect(
      md(doc(node('taskList', [node('taskItem', [p(), node('codeBlock', [text('x')])])]))),
    ).toBe('- [ ]\n\n  ```\n  x\n  ```\n');
  });

  it('code blocks: backtick fences longer than any run inside, verbatim content', () => {
    expect(md(doc(node('codeBlock', [text('a')], { language: 'js' })))).toBe('```js\na\n```\n');
    expect(md(doc(node('codeBlock', [text('```\nx')])))).toBe('````\n```\nx\n````\n');
    expect(md(doc(node('codeBlock')))).toBe('```\n```\n');
  });

  it('a code block keeps leading spaces, tabs, blank lines and a trailing newline', () => {
    const d = doc(node('codeBlock', [text('  a\n\n\tb\n')], { language: 'x' }));
    expect(md(d)).toBe('```x\n  a\n\n\tb\n\n```\n');
    expect(parseMarkdown(md(d))).toEqual(d);
  });

  it('code inside a list or a quote gets the container prefix on every line', () => {
    expect(
      md(doc(node('bulletList', [li(p(text('a')), node('codeBlock', [text('x\n\ny')]))]))),
    ).toBe('- a\n\n  ```\n  x\n\n  y\n  ```\n');
    expect(md(doc(node('blockquote', [node('codeBlock', [text('x\n\ny')])])))).toBe(
      '> ```\n> x\n>\n> y\n> ```\n',
    );
  });

  it('blockquotes and callouts prefix every line with > (empty lines >)', () => {
    expect(md(doc(node('blockquote', [p(text('a')), p(text('b'))])))).toBe('> a\n>\n> b\n');
    expect(md(doc(node('blockquote', [node('blockquote', [p(text('a'))])])))).toBe('> > a\n');
    expect(md(doc(node('callout', [p(text('a'))])))).toBe('> [!NOTE]\n> a\n');
    expect(md(doc(node('callout', [p(text('a'))], { variant: 'success' })))).toBe(
      '> [!TIP]\n> a\n',
    );
    expect(md(doc(node('callout', [p(text('a'))], { variant: 'warning' })))).toBe(
      '> [!WARNING]\n> a\n',
    );
    expect(md(doc(node('callout', [p(text('a'))], { variant: 'danger' })))).toBe(
      '> [!CAUTION]\n> a\n',
    );
    expect(md(doc(node('callout', [node('bulletList', [li(p(text('a')))])])))).toBe(
      '> [!NOTE]\n>\n> - a\n',
    );
  });

  it('details: summary escaped as HTML, a blank line around the body', () => {
    expect(
      md(
        doc(
          node('details', [
            node('detailsSummary', [text('A & B <c>')]),
            node('detailsContent', [p(text('x'))]),
          ]),
        ),
      ),
    ).toBe('<details>\n<summary>A &amp; B &lt;c&gt;</summary>\n\nx\n\n</details>\n');
  });

  it('cards, child pages and files', () => {
    const id = '0190c5e0-aaaa-7bbb-8ccc-0123456789ab';
    expect(
      md(
        doc(
          node('entityCard', undefined, { ref: 'T-205' }),
          node('childPage', undefined, { note_id: 'N-12' }),
          node('harnessImage', undefined, { file_id: id, alt: 'A *cat*', caption: 'The "cat"' }),
          node('harnessImage', undefined, { file_id: id }),
          node('harnessFile', undefined, { file_id: id, name: 'a [b].pdf' }),
        ),
      ),
    ).toBe(
      '```harness-embed\nT-205\n```\n\n```harness-subpage\nN-12\n```\n\n' +
        `![A \\*cat\\*](harness-file:${id} "The \\"cat\\"")\n\n![](harness-file:${id})\n\n` +
        `[a \\[b\\].pdf](harness-file:${id})\n`,
    );
  });
});

describe('tables', () => {
  it('GFM with | separators, the delimiter row from the header align, \\| and <br> in cells', () => {
    const t = node('table', [
      node('tableRow', [
        header('left', text('a')),
        header('center', text('b')),
        header('right', text('c')),
        header(null, text('d')),
      ]),
      node('tableRow', [
        cell(text('x | y')),
        cell(text('p'), { type: 'hardBreak' }, text('q')),
        cell(),
        cell(text('c|d', 'code')),
      ]),
    ]);
    expect(md(doc(t))).toBe(
      '| a | b | c | d |\n| :--- | :---: | ---: | --- |\n| x \\| y | p<br>q | | `c\\|d` |\n',
    );
    // the first row's align carries to the column
    const back = parseMarkdown(md(doc(t)));
    const aligns = back.content?.[0]?.content?.[1]?.content?.map((c) => c.attrs?.['align'] ?? null);
    expect(aligns).toEqual(['left', 'center', 'right', null]);
  });

  it('chip labels with | are escaped in a cell, raw outside', () => {
    expect(line(chip('T-205', 'east | west'))).toBe('[[T-205|east | west]]');
    expect(
      md(doc(node('table', [node('tableRow', [header(null, chip('T-205', 'east | west'))])]))),
    ).toBe('| [[T-205\\|east \\| west]] |\n| --- |\n');
  });
});

describe('marks', () => {
  it('delimiters', () => {
    expect(
      line(text('a', 'bold'), text(' '), text('b', 'italic'), text(' '), text('c', 'strike')),
    ).toBe('**a** *b* ~~c~~');
    expect(line(text('a', 'underline'), text(' '), text('b', 'highlight'))).toBe('<u>a</u> ==b==');
  });

  it('nesting: link, underline and highlight outside bold, italic and strike; code innermost', () => {
    expect(line(text('a', link('/x'), 'bold', 'italic', 'code'))).toBe('[***`a`***](/x)');
    expect(line(text('a', 'underline', 'bold'))).toBe('<u>**a**</u>');
    expect(line(text('a', 'bold', 'highlight'))).toBe('==**a**==');
  });

  it('a mark that continues over another keeps the longer one outside', () => {
    // overlapping runs: the bold run closes and the spans reopen italic-first, which CommonMark reads back
    const overlap = doc(p(text('a', 'bold'), text('b', 'bold', 'italic'), text('c', 'italic')));
    expect(md(overlap)).toBe('**a*****b**c*\n');
    expect(parseMarkdown(md(overlap))).toEqual(overlap);
    expect(line(text('a', 'bold'), text('b', 'bold', 'italic'), text('c', 'bold'))).toBe(
      '**a*b*c**',
    );
  });

  it('inline code: a run longer than any inside, padded by the CommonMark rule', () => {
    expect(line(text('a', 'code'))).toBe('`a`');
    expect(line(text('a`b', 'code'))).toBe('``a`b``');
    expect(line(text('`a', 'code'))).toBe('`` `a ``');
    expect(line(text('a`', 'code'))).toBe('`` a` ``');
    expect(line(text(' a ', 'code'))).toBe('`  a  `');
    expect(line(text(' a', 'code'))).toBe('` a`');
    expect(line(text('a\\', 'code'))).toBe('` a\\ `');
    expect(line(text('   ', 'code'))).toBe('`   `');
    expect(line(text(' \u00a0 ', 'code'))).toBe('`  \u00a0  `');
  });

  it('every code case reads back as the same span', () => {
    for (const value of [
      'a',
      'a`b',
      '`a',
      'a`',
      ' a ',
      ' a',
      'a ',
      '   ',
      ' ',
      '``',
      ' `` ',
      '\u00a0',
      ' \u00a0 ',
      '| x',
    ]) {
      const d = doc(p(text('x '), text(value, 'code'), text(' y')));
      expect(parseMarkdown(md(d)), JSON.stringify(value)).toEqual(d);
    }
  });

  it('hard breaks are a backslash and a newline, <br> in cells', () => {
    expect(line(text('a'), { type: 'hardBreak' }, text('b'))).toBe('a\\\nb');
  });

  it('chips and mentions', () => {
    expect(
      line(chip('T-205'), text(' '), chip('t-205', 'the task'), text(' '), mention('maya')),
    ).toBe('[[T-205]] [[T-205|the task]] @maya');
  });
});

describe('links', () => {
  it('<href> for a valid absolute http(s) link whose text equals the href', () => {
    expect(line(text('https://wrapt.example/a', link('https://wrapt.example/a')))).toBe(
      '<https://wrapt.example/a>',
    );
    expect(line(text('http://x.example', link('http://x.example')))).toBe('<http://x.example>');
  });

  it('mailto: <address> when the text is the address, compared without the scheme', () => {
    expect(line(text('maya@wrapt.example', link('mailto:maya@wrapt.example')))).toBe(
      '<maya@wrapt.example>',
    );
    expect(line(text('mailto:maya@wrapt.example', link('mailto:maya@wrapt.example')))).toBe(
      '<mailto:maya@wrapt.example>',
    );
  });

  it('a relative link whose text equals its href keeps the bracket form', () => {
    expect(line(text('/notes/N-12', link('/notes/N-12')))).toBe('[/notes/N-12](/notes/N-12)');
  });

  it('text that differs, or other marks, use [text](href)', () => {
    expect(line(text('docs', link('https://wrapt.example/a')))).toBe(
      '[docs](https://wrapt.example/a)',
    );
    expect(line(text('https://wrapt.example/a', link('https://wrapt.example/a'), 'bold'))).toBe(
      '[**https\\://wrapt.example/a**](https://wrapt.example/a)',
    );
  });

  it('a destination in <…> form when it has spaces, unbalanced parentheses or a backslash', () => {
    expect(line(text('a', link('https://wrapt.example/a b')))).toBe(
      '[a](<https://wrapt.example/a b>)',
    );
    expect(line(text('a', link('/a(b')))).toBe('[a](</a(b>)');
    expect(line(text('a', link('/a(b)c')))).toBe('[a](/a(b)c)');
    expect(line(text('a', link('/a\\b')))).toBe('[a](</a\\\\b>)');
  });

  it('a link whose href is not allowed is written as plain text', () => {
    expect(line(text('a', link('javascript:alert(1)')))).toBe('a');
    expect(line(text('a', link('data:text/html,x')), text(' b'))).toBe('a b');
  });
});

describe('escaping', () => {
  it('always: \\ ` * [ ] ~', () => {
    expect(roundTrips('\\ ` * [ ] ~ ~~x~~ ~literal~')).toBe(
      '\\\\ \\` \\* \\[ \\] \\~ \\~\\~x\\~\\~ \\~literal\\~\n',
    );
  });

  it('_ unless both neighbours are letters or digits', () => {
    expect(roundTrips('snake_case _x_ a_ _b __c__ 1_2')).toBe(
      'snake_case \\_x\\_ a\\_ \\_b \\_\\_c\\_\\_ 1_2\n',
    );
  });

  it('= in a run of two or more, and at the edges of the text', () => {
    expect(roundTrips('a = b ==x== === a==b')).toBe('a = b \\=\\=x\\=\\= \\=\\=\\= a\\=\\=b\n');
    expect(roundTrips('=')).toBe('\\=\n');
  });

  it('GFM autolink triggers: the : of scheme://, the . after www, the @ of an e-mail', () => {
    expect(
      roundTrips('https://wrapt.example http://x.example ftp://x.example HTTPS://X.EXAMPLE'),
    ).toBe('https\\://wrapt.example http\\://x.example ftp\\://x.example HTTPS\\://X.EXAMPLE\n');
    expect(roundTrips('www.wrapt.example')).toBe('www\\.wrapt.example\n');
    expect(roundTrips('maya@wrapt.example')).toBe('maya\\@wrapt.example\n');
    expect(roundTrips('a@b x.y+z@w.example')).toBe('a\\@b x.y+z\\@w.example\n');
  });

  it('< before a letter / ! ?; & when it starts an entity', () => {
    expect(roundTrips('<p>x</p> </a> <!-- c --> <?x <3 a < b')).toBe(
      '\\<p>x\\</p> \\</a> \\<!-- c --> \\<?x <3 a < b\n',
    );
    expect(roundTrips('&amp; &#35; &#x23; &lt; & &x a&b')).toBe(
      '\\&amp; \\&#35; \\&#x23; \\&lt; & &x a&b\n',
    );
  });

  it('@ where a mention would match, and after a word', () => {
    expect(roundTrips('@maya')).toBe('\\@maya\n');
    expect(roundTrips('hi @maya. (@jo) @')).toBe('hi \\@maya. (\\@jo) @\n');
    expect(roundTrips('@@x a@b')).toBe('@\\@x a\\@b\n');
    expect(roundTrips('see https://wrapt.example/@maya')).toBe(
      'see https\\://wrapt.example/\\@maya\n',
    );
  });

  it('! before [', () => {
    expect(roundTrips('![x]')).toBe('\\!\\[x\\]\n');
    expect(line(text('a!'), chip('T-1'))).toBe('a\\![[T-1]]');
  });

  it('| inside a table cell', () => {
    expect(md(doc(node('table', [node('tableRow', [header(null, text('a | b'))])])))).toBe(
      '| a \\| b |\n| --- |\n',
    );
  });

  it('line-start markers: # > - + 1. 1) and setext, thematic and delimiter lines', () => {
    expect(roundTrips('# x')).toBe('\\# x\n');
    expect(roundTrips('## x')).toBe('\\## x\n');
    expect(roundTrips('> x')).toBe('\\> x\n');
    expect(roundTrips('- x')).toBe('\\- x\n');
    expect(roundTrips('+ x')).toBe('\\+ x\n');
    expect(roundTrips('-')).toBe('\\-\n');
    expect(roundTrips('1. x')).toBe('1\\. x\n');
    expect(roundTrips('12) x')).toBe('12\\) x\n');
    expect(roundTrips('1.')).toBe('1\\.\n');
    expect(roundTrips('---')).toBe('\\---\n');
    expect(roundTrips('===')).toBe('\\=\\=\\=\n');
    expect(roundTrips('***')).toBe('\\*\\*\\*\n');
    expect(roundTrips('___')).toBe('\\_\\_\\_\n');
    expect(roundTrips('```x')).toBe('\\`\\`\\`x\n');
    expect(roundTrips('~~~')).toBe('\\~\\~\\~\n');
    expect(roundTrips('| x |')).toBe('\\| x |\n');
    expect(roundTrips('-:')).toBe('\\-:\n');
    expect(roundTrips(':---')).toBe('\\:---\n');
    expect(roundTrips('--- | ---')).toBe('\\--- | ---\n');
    // not at the start of a line: nothing to escape
    expect(roundTrips('a - b 1. c # d > e')).toBe('a - b 1. c # d > e\n');
    expect(roundTrips('1.5 and 2024')).toBe('1.5 and 2024\n');
  });

  it('line-start markers after a hard break', () => {
    const d = doc(
      p(text('a'), { type: 'hardBreak' }, text('# b'), { type: 'hardBreak' }, text('- c')),
    );
    expect(md(d)).toBe('a\\\n\\# b\\\n\\- c\n');
    expect(parseMarkdown(md(d))).toEqual(d);
  });

  it('syntax-like text that is not unmarked syntax at all', () => {
    for (const value of [
      '[[T-205]]',
      '<u>x</u>',
      '[x](y)',
      '![i](u)',
      '[^1]',
      '[!NOTE]',
      '$x$',
      '<details>',
      '<!-- id:abc -->',
    ]) {
      roundTrips(value);
    }
  });
});

describe('determinism', () => {
  it('the same document twice gives the same text', () => {
    const d = doc(p(text('a', 'bold')), node('bulletList', [li(p(text('b')))]));
    expect(md(d)).toBe(md(d));
  });

  it('documents that differ only in block ids give identical output', () => {
    const plain = doc(
      node('heading', [text('a')]),
      node('bulletList', [li(p(text('b')))]),
      node('table', [node('tableRow', [header(null, text('c'))])]),
    );
    const withIds = doc(
      node('heading', [text('a')], { id: 'h1' }),
      node('bulletList', [node('listItem', [p(text('b'))], { id: 'i1' })], { id: 'l1' }),
      node('table', [node('tableRow', [header(null, text('c'))])], { id: 't1' }),
    );
    expect(md(withIds)).toBe(md(plain));
  });

  it('serialize(doc) = serialize(canonicalizeDoc(doc))', () => {
    const messy = doc(p(), p(text('  a ', 'bold')), p());
    expect(md(messy)).toBe('**a**\n');
  });

  it('normalizeMarkdown is parse then serialize', () => {
    expect(normalizeMarkdown('* a\n+ b\n\n_x_  \ny')).toBe('- a\n- b\n\n*x*\\\ny\n');
  });
});
