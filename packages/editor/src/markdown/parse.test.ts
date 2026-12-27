import { describe, expect, it } from 'vitest';
import { canonicalizeDoc } from './canonicalize.ts';
import { parseMarkdown } from './parse.ts';
import { doc, link, loadHtmlCases, node, p, text } from './test-utils.ts';
import { validateDoc } from '../schema/validate.ts';

/** The inputs of the suite: every one must parse into the canonical domain and validate. */
const seen: string[] = [];
const parse = (markdown: string) => {
  seen.push(markdown);
  return parseMarkdown(markdown);
};

const para = (...content: ReturnType<typeof text>[]) => p(...content);
const chip = (ref: string, label?: string) => ({
  type: 'entityRef',
  attrs: label === undefined ? { ref } : { ref, label },
});
const mention = (handle: string) => ({ type: 'mention', attrs: { handle } });

describe('blocks', () => {
  it('an empty or blank document is one empty paragraph', () => {
    expect(parse('')).toEqual(doc(p()));
    expect(parse('\n\n  \n')).toEqual(doc(p()));
  });

  it('blank lines never create empty paragraphs', () => {
    expect(parse('a\n\n\n\nb\n\n\n')).toEqual(doc(para(text('a')), para(text('b'))));
  });

  it('soft line breaks read as a space; two spaces or a backslash make a hard break', () => {
    expect(parse('a\n   b')).toEqual(doc(para(text('a b'))));
    expect(parse('a  \nb\\\nc')).toEqual(
      doc(p(text('a'), { type: 'hardBreak' }, text('b'), { type: 'hardBreak' }, text('c'))),
    );
  });

  it('headings: ATX, setext, closing hashes, levels above 3 become 3', () => {
    expect(parse('# a #\n\n## b\n\n### c\n\n#### d\n\n###### e\n\nf\n===\n\ng\n---')).toEqual(
      doc(
        node('heading', [text('a')]),
        node('heading', [text('b')], { level: 2 }),
        node('heading', [text('c')], { level: 3 }),
        node('heading', [text('d')], { level: 3 }),
        node('heading', [text('e')], { level: 3 }),
        node('heading', [text('f')]),
        node('heading', [text('g')], { level: 2 }),
      ),
    );
  });

  it('thematic breaks of every spelling are horizontal rules', () => {
    expect(parse('***\n\n___\n\n* * *\n\n---')).toEqual(
      doc(...Array.from({ length: 4 }, () => node('horizontalRule'))),
    );
  });

  it('lists: bullets of every spelling merge, ordered lists keep their start, numbers count up', () => {
    expect(parse('* a\n- b\n+ c')).toEqual(
      doc(
        node('bulletList', [
          node('listItem', [p(text('a'))]),
          node('listItem', [p(text('b'))]),
          node('listItem', [p(text('c'))]),
        ]),
      ),
    );
    expect(parse('3) a\n9) b')).toEqual(
      doc(
        node('orderedList', [node('listItem', [p(text('a'))]), node('listItem', [p(text('b'))])], {
          start: 3,
        }),
      ),
    );
  });

  it('task lists, including empty items, and a list mixing both kinds splits', () => {
    expect(parse('- [ ] a\n- [x] b\n- [ ]\n- c')).toEqual(
      doc(
        node('taskList', [
          node('taskItem', [p(text('a'))]),
          node('taskItem', [p(text('b'))], { checked: true }),
          node('taskItem', [p()]),
        ]),
        node('bulletList', [node('listItem', [p(text('c'))])]),
      ),
    );
  });

  it('nested lists, loose items and a list item that starts with a block', () => {
    expect(parse('- a\n  - b\n\n  c\n-\n  ```\n  x\n  ```')).toEqual(
      doc(
        node('bulletList', [
          node('listItem', [
            p(text('a')),
            node('bulletList', [node('listItem', [p(text('b'))])]),
            p(text('c')),
          ]),
          node('listItem', [p(), node('codeBlock', [text('x')])]),
        ]),
      ),
    );
  });

  it('code blocks keep their text exactly, with any fence and indented code', () => {
    expect(parse('```js\n\n  a\t\n\n```')).toEqual(
      doc(node('codeBlock', [text('\n  a\t\n')], { language: 'js' })),
    );
    expect(parse('~~~\nx\n~~~')).toEqual(doc(node('codeBlock', [text('x')])));
    expect(parse('    indented\n    code')).toEqual(
      doc(node('codeBlock', [text('indented\ncode')])),
    );
    expect(parse('```\n```')).toEqual(doc(node('codeBlock')));
    expect(parse('````\n```\nx\n```\n````')).toEqual(doc(node('codeBlock', [text('```\nx\n```')])));
  });

  it('blockquotes nest', () => {
    expect(parse('> a\n>\n> > b')).toEqual(
      doc(node('blockquote', [p(text('a')), node('blockquote', [p(text('b'))])])),
    );
  });
});

describe('marks and inline text', () => {
  it('_em_, __strong__, ~del~ and ~~del~~ become the canonical marks', () => {
    expect(parse('_a_ __b__ ~c~ ~~d~~ *e* **f**')).toEqual(
      doc(
        p(
          text('a', 'italic'),
          text(' '),
          text('b', 'bold'),
          text(' '),
          text('c', 'strike'),
          text(' '),
          text('d', 'strike'),
          text(' '),
          text('e', 'italic'),
          text(' '),
          text('f', 'bold'),
        ),
      ),
    );
  });

  it('marks sit in schema rank order whatever the nesting in the source', () => {
    expect(parse('*[**a**](https://wrapt.example)*')).toEqual(
      doc(p(text('a', link('https://wrapt.example'), 'bold', 'italic'))),
    );
  });

  it('code spans: padding is stripped once, other marks can wrap them', () => {
    expect(parse('`a` `` ` `` ` a ` `  `')).toEqual(
      doc(
        p(
          text('a', 'code'),
          text(' '),
          text('`', 'code'),
          text(' '),
          text('a', 'code'),
          text(' '),
          text('  ', 'code'),
        ),
      ),
    );
    expect(parse('**`x`**')).toEqual(doc(p(text('x', 'bold', 'code'))));
    expect(parse('[`api`](https://wrapt.example/api)')).toEqual(
      doc(p(text('api', link('https://wrapt.example/api'), 'code'))),
    );
  });

  it('no entity is decoded: text stays as written', () => {
    expect(parse('a &amp; b &lt;')).toEqual(doc(p(text('a &amp; b &lt;'))));
    expect(parse('\\&amp;')).toEqual(doc(p(text('&amp;'))));
  });

  it('highlight: ==text==', () => {
    expect(parse('a ==b *c*== d')).toEqual(
      doc(p(text('a '), text('b ', 'highlight'), text('c', 'italic', 'highlight'), text(' d'))),
    );
    expect(parse('a == b == c ===x=== ==')).toEqual(doc(p(text('a == b == c ===x=== =='))));
  });

  it('underline: <u>text</u>; an unclosed tag is literal text', () => {
    expect(parse('a <u>b **c**</u> d')).toEqual(
      doc(p(text('a '), text('b ', 'underline'), text('c', 'bold', 'underline'), text(' d'))),
    );
    expect(parse('<u>open')).toEqual(doc(p(text('<u>open'))));
    expect(parse('<u></u>')).toEqual(doc(p(text('<u></u>'))));
  });
});

describe('links', () => {
  it('inline links, titles dropped, reference links resolved', () => {
    expect(parse('[a](https://wrapt.example "title") [b][r]\n\n[r]: /notes/N-12')).toEqual(
      doc(p(text('a', link('https://wrapt.example')), text(' '), text('b', link('/notes/N-12')))),
    );
  });

  it('GFM autolinks: bare URL, www. URL, e-mail, and <…> forms', () => {
    expect(parse('https://wrapt.example/a, www.wrapt.example maya@wrapt.example')).toEqual(
      doc(
        p(
          text('https://wrapt.example/a', link('https://wrapt.example/a')),
          text(', '),
          text('http://www.wrapt.example', link('http://www.wrapt.example')),
          text(' '),
          text('maya@wrapt.example', link('mailto:maya@wrapt.example')),
        ),
      ),
    );
    expect(parse('<https://wrapt.example> <maya@wrapt.example>')).toEqual(
      doc(
        p(
          text('https://wrapt.example', link('https://wrapt.example')),
          text(' '),
          text('maya@wrapt.example', link('mailto:maya@wrapt.example')),
        ),
      ),
    );
  });

  it('a link with a disallowed protocol is just its text', () => {
    expect(parse('[x](javascript:alert(1)) [y](data:text/html,x) [z](//evil.example)')).toEqual(
      doc(p(text('x y z'))),
    );
  });

  it('a relative link whose text equals its href stays a link', () => {
    expect(parse('[/notes/N-12](/notes/N-12)')).toEqual(
      doc(p(text('/notes/N-12', link('/notes/N-12')))),
    );
  });

  it('destinations in <…> form and with balanced parentheses', () => {
    expect(parse('[a](<https://wrapt.example/a b>) [c](/x_(y))')).toEqual(
      doc(p(text('a', link('https://wrapt.example/a b')), text(' '), text('c', link('/x_(y)')))),
    );
  });

  it('an image that is not a harness-file becomes a link with its alt text, or the URL', () => {
    expect(parse('![alt](https://wrapt.example/x.png) ![](https://wrapt.example/y.png)')).toEqual(
      doc(
        p(
          text('alt', link('https://wrapt.example/x.png')),
          text(' '),
          text('https://wrapt.example/y.png', link('https://wrapt.example/y.png')),
        ),
      ),
    );
    expect(parse('![alt](javascript:x)')).toEqual(doc(p(text('alt'))));
  });
});

describe('harness-file images and files', () => {
  const id = '0190c5e0-aaaa-7bbb-8ccc-0123456789ab';

  it('alone in a paragraph they are blocks', () => {
    expect(parse(`![A \\*cat\\*](harness-file:${id} "The \\"cat\\"")`)).toEqual(
      doc(node('harnessImage', undefined, { file_id: id, alt: 'A *cat*', caption: 'The "cat"' })),
    );
    expect(parse(`![](harness-file:${id})`)).toEqual(
      doc(node('harnessImage', undefined, { file_id: id })),
    );
    expect(parse(`[report.pdf](harness-file:${id})`)).toEqual(
      doc(node('harnessFile', undefined, { file_id: id, name: 'report.pdf' })),
    );
  });

  it('inside other text they are link marks', () => {
    expect(parse(`see [report.pdf](harness-file:${id}) now`)).toEqual(
      doc(p(text('see '), text('report.pdf', link(`harness-file:${id}`)), text(' now'))),
    );
    expect(parse(`a ![cat](harness-file:${id})`)).toEqual(
      doc(p(text('a '), text('cat', link(`harness-file:${id}`)))),
    );
  });

  it('a harness-file URL that is not a UUID is only a link', () => {
    expect(parse('[x](harness-file:abc)')).toEqual(doc(p(text('x', link('harness-file:abc')))));
  });
});

describe('entityRef tokenizer: [[ref|label]]', () => {
  it('matches what parseTextRef accepts, with canonical refs', () => {
    expect(parse('[[T-205]] [[t-205|the task]] [[M-41@01:40]] [[gh:org/x]]')).toEqual(
      doc(
        p(
          { ...chip('T-205') },
          text(' '),
          { ...chip('T-205', 'the task') },
          text(' '),
          { ...chip('M-41@01:40') },
          text(' [[gh:org/x]]'),
        ),
      ),
    );
  });

  it('a label may contain |', () => {
    expect(parse('[[T-205|east | west]]')).toEqual(doc(p(chip('T-205', 'east | west'))));
  });

  it('inside a table cell the pipes are escaped, and unescaped by the table', () => {
    expect(parse('| a |\n| --- |\n| [[T-205\\|east \\| west]] |')).toEqual(
      doc(
        node('table', [
          node('tableRow', [node('tableHeader', [p(text('a'))])]),
          node('tableRow', [node('tableCell', [p(chip('T-205', 'east | west'))])]),
        ]),
      ),
    );
  });

  it('rejected grammars are literal text', () => {
    for (const bad of ['[[]]', '[[T-0]]', '[[nope]]', '[[T-205|]]', '[[T-205']) {
      expect(parse(bad)).toEqual(doc(p(text(bad))));
    }
  });

  it('a label cannot span lines (the soft break becomes a space, so the text stays literal)', () => {
    expect(parse('[[T-205|a\nb]]')).toEqual(doc(p(text('[[T-205|a b]]'))));
  });

  it('ends at the first ]] (a label never contains one)', () => {
    expect(parse('[[T-205|a]]b]]')).toEqual(doc(p(chip('T-205', 'a'), text('b]]'))));
  });

  it('is opaque to emphasis: a * in a label does not close a bold span', () => {
    expect(parse('**a [[T-1|x*y]] b**')).toEqual(
      doc(
        p(
          text('a ', 'bold'),
          { ...chip('T-1', 'x*y'), marks: [{ type: 'bold' }] },
          text(' b', 'bold'),
        ),
      ),
    );
  });

  it('does not match when escaped', () => {
    expect(parse('\\[[T-205]]')).toEqual(doc(p(text('[[T-205]]'))));
  });
});

describe('mention tokenizer: @handle (mentions.rs)', () => {
  it('a mention at the start, after a space or punctuation', () => {
    expect(parse('@maya hi (@jo) "@a1"')).toEqual(
      doc(p(mention('maya'), text(' hi ('), mention('jo'), text(') "'), mention('a1'), text('"'))),
    );
  });

  it('trailing . - _ belong to the sentence', () => {
    expect(parse('thanks @maya.')).toEqual(doc(p(text('thanks '), mention('maya'), text('.'))));
    expect(parse('@a.b_c-d, @jo!')).toEqual(
      doc(p(mention('a.b_c-d'), text(', '), mention('jo'), text('!'))),
    );
    expect(parse('thanks @maya-')).toEqual(doc(p(text('thanks '), mention('maya'), text('-'))));
  });

  it('e-mail addresses and words are not mentions', () => {
    expect(parse('maya@wrapt.example')).toEqual(
      doc(p(text('maya@wrapt.example', link('mailto:maya@wrapt.example')))),
    );
    for (const s of [
      'a@b',
      '@@maya',
      '@',
      '@-bad',
      '@.bad',
      '@_bad',
      '@maya@wrapt.example',
      'é@maya',
      '日本@maya',
    ]) {
      expect(JSON.stringify(parse(s))).not.toContain('"mention"');
    }
  });

  it('an escaped @ is literal', () => {
    expect(parse('\\@maya')).toEqual(doc(p(text('@maya'))));
    expect(parse('\\@maya @jo')).toEqual(doc(p(text('@maya '), mention('jo'))));
  });

  it('never in code, URLs, autolinks or link destinations', () => {
    expect(JSON.stringify(parse('use `@maya` here'))).not.toContain('"mention"');
    expect(JSON.stringify(parse('see https://example.com/@maya now'))).not.toContain('"mention"');
    expect(JSON.stringify(parse('<https://example.com/@maya>'))).not.toContain('"mention"');
    expect(JSON.stringify(parse('[link](https://example.com/@maya)'))).not.toContain('"mention"');
    expect(JSON.stringify(parse('```\n@maya\n```'))).not.toContain('"mention"');
    expect(parse('[@maya](https://wrapt.example) @jo')).toEqual(
      doc(
        p({ ...mention('maya'), marks: [link('https://wrapt.example')] }, text(' '), mention('jo')),
      ),
    );
  });

  it('handles are at most 39 characters', () => {
    expect(JSON.stringify(parse(`@${'a'.repeat(40)}`))).not.toContain('"mention"');
    expect(JSON.stringify(parse(`@${'a'.repeat(39)}`))).toContain('"mention"');
  });
});

describe('details tokenizer', () => {
  it('summary and body, with nesting counted', () => {
    expect(
      parse(
        '<details>\n<summary>A &amp; B</summary>\n\nbody\n\n<details>\n<summary>in</summary>\n\nx\n\n</details>\n\n</details>\n\nafter',
      ),
    ).toEqual(
      doc(
        node('details', [
          node('detailsSummary', [text('A & B')]),
          node('detailsContent', [
            p(text('body')),
            node('details', [
              node('detailsSummary', [text('in')]),
              node('detailsContent', [p(text('x'))]),
            ]),
          ]),
        ]),
        p(text('after')),
      ),
    );
  });

  it('`<details open>` is a details; no summary is an empty summary', () => {
    expect(parse('<details open>\nbody\n</details>')).toEqual(
      doc(node('details', [node('detailsSummary'), node('detailsContent', [p(text('body'))])])),
    );
  });

  it('an unclosed <details> is literal text', () => {
    expect(parse('<details>\nx')).toEqual(doc(p(text('<details>\nx'.replace('\n', ' ')))));
  });

  it('a </details> inside a code fence does not close it', () => {
    expect(parse('<details>\n\n```\n</details>\n```\n\n</details>')).toEqual(
      doc(
        node('details', [
          node('detailsSummary'),
          node('detailsContent', [node('codeBlock', [text('</details>')])]),
        ]),
      ),
    );
  });

  it('works inside a list item', () => {
    const parsed = parse('- <details>\n  <summary>s</summary>\n\n  b\n\n  </details>');
    expect(JSON.stringify(parsed)).toContain('"details"');
  });
});

describe('alerts', () => {
  it('maps the four GitHub alert kinds to callout variants', () => {
    for (const [kind, variant] of [
      ['NOTE', 'info'],
      ['TIP', 'success'],
      ['WARNING', 'warning'],
      ['CAUTION', 'danger'],
    ] as const) {
      expect(parse(`> [!${kind}]\n> body`)).toEqual(
        doc(node('callout', [p(text('body'))], variant === 'info' ? undefined : { variant })),
      );
    }
  });

  it('content may follow after a blank line and hold blocks', () => {
    expect(parse('> [!WARNING]\n>\n> - a\n>\n> b')).toEqual(
      doc(
        node('callout', [node('bulletList', [node('listItem', [p(text('a'))])]), p(text('b'))], {
          variant: 'warning',
        }),
      ),
    );
  });

  it('an alert with no body keeps one empty paragraph', () => {
    expect(parse('> [!NOTE]')).toEqual(doc(node('callout', [p()])));
  });

  it('another kind is a blockquote with the first line as text', () => {
    expect(parse('> [!IMPORTANT]\n> x')).toEqual(
      doc(node('blockquote', [p(text('[!IMPORTANT] x'))])),
    );
  });
});

describe('Wrapt fences', () => {
  it('harness-embed and harness-subpage with valid bodies', () => {
    expect(parse('```harness-embed\nT-205\n```\n\n```harness-subpage\nN-12\n```')).toEqual(
      doc(
        node('entityCard', undefined, { ref: 'T-205' }),
        node('childPage', undefined, { note_id: 'N-12' }),
      ),
    );
    expect(parse('```harness-embed\nm-41@01:40\n```')).toEqual(
      doc(node('entityCard', undefined, { ref: 'M-41@01:40' })),
    );
  });

  it('invalid bodies and harness-view stay code blocks', () => {
    expect(parse('```harness-embed\nnot a ref\n```')).toEqual(
      doc(node('codeBlock', [text('not a ref')], { language: 'harness-embed' })),
    );
    expect(parse('```harness-subpage\nT-12\n```')).toEqual(
      doc(node('codeBlock', [text('T-12')], { language: 'harness-subpage' })),
    );
    expect(parse('```harness-view\nselect 1\n```')).toEqual(
      doc(node('codeBlock', [text('select 1')], { language: 'harness-view' })),
    );
  });
});

describe('tables', () => {
  it('header, alignment, inline marks and <br> in cells', () => {
    expect(parse('| a | **b** | c |\n|:--|:-:|--:|\n| x<br>y | `p\\|q` | |')).toEqual(
      doc(
        node('table', [
          node('tableRow', [
            node('tableHeader', [p(text('a'))], { align: 'left' }),
            node('tableHeader', [p(text('b', 'bold'))], { align: 'center' }),
            node('tableHeader', [p(text('c'))], { align: 'right' }),
          ]),
          node('tableRow', [
            node('tableCell', [p(text('x'), { type: 'hardBreak' }, text('y'))], { align: 'left' }),
            node('tableCell', [p(text('p|q', 'code'))], { align: 'center' }),
            node('tableCell', [p()], { align: 'right' }),
          ]),
        ]),
      ),
    );
  });

  it('<br>, <br/> and <br /> outside a cell are literal text', () => {
    expect(parse('a<br>b<br/>c<br />d')).toEqual(doc(p(text('a<br>b<br/>c<br />d'))));
  });
});

describe('raw HTML is literal text', () => {
  it('block and inline HTML, comments other than id markers', () => {
    expect(parse('<p>hello</p>')).toEqual(doc(p(text('<p>hello</p>'))));
    expect(parse('<div>a</div>')).toEqual(doc(p(text('<div>a</div>'))));
    expect(parse('x <em>y</em> <span style="color:red">z</span>')).toEqual(
      doc(p(text('x <em>y</em> <span style="color:red">z</span>'))),
    );
    expect(parse('a <!-- note --> b')).toEqual(doc(p(text('a <!-- note --> b'))));
    expect(parse('<!-- note -->\n\nb')).toEqual(doc(p(text('<!-- note -->')), p(text('b'))));
    expect(parse('<script>alert(1)</script>')).toEqual(doc(p(text('<script>alert(1)</script>'))));
  });

  it('footnotes, math and definition lists are literal text', () => {
    expect(parse('a[^1]\n\n[^1]: note')).toEqual(doc(p(text('a[^1]')), p(text('[^1]: note'))));
    expect(parse('$x^2$')).toEqual(doc(p(text('$x^2$'))));
    expect(parse('Term\n: definition')).toEqual(doc(p(text('Term : definition'))));
  });
});

describe('HTML-bearing inputs (the same file runs in jsdom)', () => {
  it.each(loadHtmlCases())('gives the reviewed result for $input', ({ input, expected }) => {
    expect(parse(input)).toEqual(expected);
  });
});

describe('block id markers', () => {
  it('<!-- id:… --> is ignored, as a line and inline', () => {
    expect(parse('<!-- id:abc123 -->\nfirst\n\n<!-- id:def456 -->\n- item')).toEqual(
      doc(p(text('first')), node('bulletList', [node('listItem', [p(text('item'))])])),
    );
    expect(parse('a <!-- id:abc --> b')).toEqual(doc(p(text('a  b'))));
  });
});

describe('the canonical domain', () => {
  it('everything the suite parsed is already canonical and valid', () => {
    expect(seen.length).toBeGreaterThan(50);
    for (const source of seen) {
      const parsed = parseMarkdown(source);
      expect(canonicalizeDoc(parsed), source).toEqual(parsed);
      const checked = validateDoc(parsed);
      expect(checked.ok, `${source}: ${checked.ok ? '' : checked.error}`).toBe(true);
    }
  });
});
