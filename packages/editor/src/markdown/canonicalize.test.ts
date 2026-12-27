import { describe, expect, it } from 'vitest';
import { canonicalizeDoc } from './canonicalize.ts';
import { parseMarkdown } from './parse.ts';
import { serializeMarkdown } from './serialize.ts';
import { doc, link, node, p, stripNotRepresented, text } from './test-utils.ts';
import { validateDoc } from '../schema/validate.ts';
import type { DocNode } from './types.ts';

/**
 * One JSON counterexample per step of `canonicalizeDoc` (plan 4.3). Each case asserts the
 * canonical form, that canonicalizing again changes nothing, and that Markdown carries the
 * document: `parse(serialize(doc)) = canonicalizeDoc(doc)`.
 */
function canonical(input: DocNode, expected: DocNode): void {
  const once = canonicalizeDoc(input);
  expect(once).toEqual(expected);
  expect(canonicalizeDoc(once)).toEqual(once);
  expect(validateDoc(once)).toEqual({ ok: true });
  expect(stripNotRepresented(parseMarkdown(serializeMarkdown(input)))).toEqual(
    stripNotRepresented(once),
  );
}

const cell = (...content: DocNode[]) => node('tableCell', [p(...content)]);
const header = (...content: DocNode[]) => node('tableHeader', [p(...content)]);
const row = (...cells: DocNode[]) => node('tableRow', cells);
const chip = (label?: unknown) => ({
  type: 'entityRef',
  attrs: label === undefined ? { ref: 'T-205' } : { ref: 'T-205', label },
});
const embed = (body: string, language = 'harness-embed') =>
  node('codeBlock', [text(body)], { language });

describe('step 1: text edges and mark edges', () => {
  it('trims a paragraph and moves a mark edge outside the mark', () => {
    canonical(
      doc(p(text('  hello ', 'bold'), text('world  '))),
      doc(p(text('hello', 'bold'), text(' world'))),
    );
  });

  it('a bold mark with a trailing space gives the space to the text after it', () => {
    canonical(
      doc(p(text('a '), text('b ', 'bold'), text('c'))),
      doc(p(text('a '), text('b', 'bold'), text(' c'))),
    );
  });

  it('whitespace inside a mark that continues stays', () => {
    canonical(
      doc(p(text('a', 'bold'), text(' ', 'bold', 'italic'), text('b', 'bold'))),
      doc(p(text('a b', 'bold'))),
    );
  });

  it('whitespace between hard breaks goes; hard breaks at the edges go', () => {
    canonical(
      doc(
        p({ type: 'hardBreak' }, text(' a '), { type: 'hardBreak' }, text(' b'), {
          type: 'hardBreak',
        }),
      ),
      doc(p(text('a'), { type: 'hardBreak' }, text('b'))),
    );
  });

  it('a tab outside code is a space', () => {
    canonical(doc(p(text('a\tb'))), doc(p(text('a b'))));
  });

  it('merges adjacent text with equal marks and sorts marks by schema rank', () => {
    canonical(
      doc(p(text('a', 'italic', 'bold'), text('b', 'bold', 'italic'))),
      doc(p(text('ab', 'bold', 'italic'))),
    );
  });

  describe('exemptions: code keeps every character', () => {
    it('a code block keeps leading spaces, a tab, blank lines and a trailing newline', () => {
      const code = node('codeBlock', [text('  a\n\n\tb\n\n  \n')], { language: 'js' });
      canonical(doc(code), doc(code));
    });

    it('a code span at a block edge keeps its edge spaces', () => {
      const d = doc(p(text(' a ', 'code'), text('x'), text(' b ', 'code')));
      canonical(d, d);
    });

    it('a code span next to bold text with a space between them', () => {
      canonical(
        doc(p(text('c', 'code'), text(' b', 'bold'))),
        doc(p(text('c', 'code'), text(' '), text('b', 'bold'))),
      );
    });

    it('a code span with a link and bold keeps edge spaces inside the span', () => {
      const d = doc(p(text('a '), text(' x ', link('https://wrapt.example'), 'bold', 'code')));
      canonical(d, d);
    });
  });
});

describe('step 2: empty paragraphs', () => {
  it('between blocks they go', () => {
    canonical(
      doc(p(text('a')), p(), node('horizontalRule'), p()),
      doc(p(text('a')), node('horizontalRule')),
    );
  });

  it('an otherwise empty document or container keeps one', () => {
    canonical(doc(p(), p()), doc(p()));
    canonical(doc(node('blockquote', [p(), p()])), doc(node('blockquote', [p()])));
  });

  it('a list item keeps the empty first paragraph its block needs', () => {
    canonical(
      doc(node('bulletList', [node('listItem', [p(), node('codeBlock', [text('x')])])])),
      doc(node('bulletList', [node('listItem', [p(), node('codeBlock', [text('x')])])])),
    );
    canonical(
      doc(node('bulletList', [node('listItem', [p(), p(text('x'))])])),
      doc(node('bulletList', [node('listItem', [p(text('x'))])])),
    );
  });
});

describe('step 3: adjacent lists of one kind', () => {
  it('merge into the first, whatever separated them', () => {
    const item = (t: string) => node('listItem', [p(text(t))]);
    canonical(
      doc(node('bulletList', [item('a')]), node('bulletList', [item('b')])),
      doc(node('bulletList', [item('a'), item('b')])),
    );
    canonical(
      doc(node('bulletList', [item('a')]), p(), node('bulletList', [item('b')])),
      doc(node('bulletList', [item('a'), item('b')])),
    );
    canonical(
      doc(
        node('orderedList', [item('a')], { start: 3 }),
        node('orderedList', [item('b')], { start: 9 }),
      ),
      doc(node('orderedList', [item('a'), item('b')], { start: 3 })),
    );
    const task = (t: string) => node('taskItem', [p(text(t))]);
    canonical(
      doc(node('taskList', [task('a')]), node('taskList', [task('b')])),
      doc(node('taskList', [task('a'), task('b')])),
    );
  });

  it('lists of different kinds stay apart', () => {
    const d = doc(
      node('bulletList', [node('listItem', [p(text('a'))])]),
      node('orderedList', [node('listItem', [p(text('b'))])]),
      node('taskList', [node('taskItem', [p(text('c'))])]),
    );
    canonical(d, d);
  });
});

describe('step 4: tables', () => {
  it('a headerless table gets a header row; every other row is body cells', () => {
    canonical(
      doc(
        node('table', [
          row(cell(text('a')), cell(text('b'))),
          row(header(text('c')), cell(text('d'))),
        ]),
      ),
      doc(
        node('table', [
          row(header(text('a')), header(text('b'))),
          row(cell(text('c')), cell(text('d'))),
        ]),
      ),
    );
  });

  it('merged cells split and ragged rows are padded', () => {
    canonical(
      doc(
        node('table', [
          row(node('tableHeader', [p(text('a'))], { colspan: 2 }), header(text('b'))),
          row(cell(text('c'))),
        ]),
      ),
      doc(
        node('table', [
          row(header(text('a')), header(), header(text('b'))),
          row(cell(text('c')), cell(), cell()),
        ]),
      ),
    );
    canonical(
      doc(
        node('table', [
          row(header(text('a')), header(text('b'))),
          row(node('tableCell', [p(text('x'))], { rowspan: 2 }), cell(text('y'))),
          row(cell(text('z'))),
        ]),
      ),
      doc(
        node('table', [
          row(header(text('a')), header(text('b'))),
          row(cell(text('x')), cell(text('y'))),
          row(cell(), cell(text('z'))),
        ]),
      ),
    );
  });

  it('a value after a merged cell stays under its own header', () => {
    canonical(
      doc(
        node('table', [
          row(header(text('A')), header(text('B')), header(text('C'))),
          row(node('tableCell', [p(text('AB'))], { colspan: 2 }), cell(text('C value'))),
        ]),
      ),
      doc(
        node('table', [
          row(header(text('A')), header(text('B')), header(text('C'))),
          row(cell(text('AB')), cell(), cell(text('C value'))),
        ]),
      ),
    );
  });

  it('a column takes the align of its first cell', () => {
    canonical(
      doc(
        node('table', [
          row(node('tableHeader', [p(text('a'))], { align: 'right' }), header(text('b'))),
          row(
            node('tableCell', [p(text('x'))], { align: 'left' }),
            node('tableCell', [p(text('y'))], { align: 'center' }),
          ),
        ]),
      ),
      doc(
        node('table', [
          row(node('tableHeader', [p(text('a'))], { align: 'right' }), header(text('b'))),
          row(node('tableCell', [p(text('x'))], { align: 'right' }), cell(text('y'))),
        ]),
      ),
    );
  });

  it('hard breaks in cells survive as <br>', () => {
    const d = doc(node('table', [row(header(text('a'), { type: 'hardBreak' }, text('b')))]));
    canonical(d, d);
  });
});

describe('step 5: headings', () => {
  it('level 5 becomes 3 and a hard break becomes a space', () => {
    canonical(
      doc(node('heading', [text('a'), { type: 'hardBreak' }, text('b')], { level: 5 })),
      doc(node('heading', [text('a b')], { level: 3 })),
    );
  });
});

describe('step 6: chip labels', () => {
  it('a label ADR-0008 rejects is dropped', () => {
    for (const bad of ['', '   ', 'x]]y', 'two\nlines', 'a'.repeat(201), 'ends with ]']) {
      canonical(doc(p(chip(bad))), doc(p(chip())));
    }
  });

  it('a valid label is trimmed and may hold |', () => {
    canonical(doc(p(chip('  east | west  '))), doc(p(chip('east | west'))));
    canonical(doc(p(chip('a'.repeat(200)))), doc(p(chip('a'.repeat(200)))));
  });

  it('a ref the grammar rejects becomes its text; a ref is canonical', () => {
    canonical(doc(p({ type: 'entityRef', attrs: { ref: 'nope', label: 'x' } })), doc(p(text('x'))));
    canonical(doc(p({ type: 'entityRef', attrs: { ref: 't-205' } })), doc(p(chip())));
  });

  it('a chip carries no link or code mark', () => {
    canonical(
      doc(
        p({
          ...chip(),
          marks: [{ type: 'link', attrs: { href: '/x' } }, { type: 'code' }, { type: 'bold' }],
        }),
      ),
      doc(p({ ...chip(), marks: [{ type: 'bold' }] })),
    );
  });

  it('inside a table cell a backslash before a pipe cannot be written, so the label goes', () => {
    canonical(
      doc(node('table', [row(header({ ...chip('a\\|b') }))])),
      doc(node('table', [row(header(chip()))])),
    );
  });
});

describe('step 7: links', () => {
  it('a link whose href is not allowed is removed and its text stays', () => {
    canonical(
      doc(
        p(
          text('a', link('javascript:alert(1)')),
          text('b', link('data:text/html,x')),
          text('c', link('//evil.example')),
          text('d', link('/ok')),
        ),
      ),
      doc(p(text('abc'), text('d', link('/ok')))),
    );
  });

  it('a paragraph that is one harness-file link is a file block', () => {
    const id = '0190c5e0-aaaa-7bbb-8ccc-0123456789ab';
    canonical(
      doc(p(text('report.pdf', link(`harness-file:${id}`)))),
      doc(node('harnessFile', undefined, { file_id: id, name: 'report.pdf' })),
    );
    // inside other text it stays a link
    const d = doc(p(text('see '), text('report.pdf', link(`harness-file:${id}`))));
    canonical(d, d);
  });
});

describe('step 8: line breaks inside inline text', () => {
  it('outside code they become hard breaks', () => {
    canonical(
      doc(p(text('a\nb\r\nc'))),
      doc(p(text('a'), { type: 'hardBreak' }, text('b'), { type: 'hardBreak' }, text('c'))),
    );
  });

  it('inside a code span they become a single space', () => {
    canonical(doc(p(text('a\nb', 'code'))), doc(p(text('a b', 'code'))));
  });
});

describe('step 9: reserved fences', () => {
  it('a harness-embed code block with a valid ref is a card', () => {
    canonical(doc(embed('T-205')), doc(node('entityCard', undefined, { ref: 'T-205' })));
    canonical(doc(embed('t-205\n')), doc(node('entityCard', undefined, { ref: 'T-205' })));
  });

  it('with another body it stays code', () => {
    canonical(doc(embed('not a ref')), doc(embed('not a ref')));
  });

  it('a harness-subpage code block with a page key is a child page', () => {
    canonical(
      doc(embed('N-12', 'harness-subpage')),
      doc(node('childPage', undefined, { note_id: 'N-12' })),
    );
    canonical(doc(embed('T-12', 'harness-subpage')), doc(embed('T-12', 'harness-subpage')));
  });

  it('a card or child page whose ref is invalid is written as the code block it reads as', () => {
    canonical(doc(node('entityCard', undefined, { ref: 'bad ref' })), doc(embed('bad ref')));
    canonical(
      doc(node('childPage', undefined, { note_id: 'T-5' })),
      doc(embed('T-5', 'harness-subpage')),
    );
  });
});

describe('mentions', () => {
  const mention = (handle: string) => ({ type: 'mention', attrs: { handle } });

  it('a mention next to a word character becomes text', () => {
    canonical(doc(p(text('maya'), mention('jo'))), doc(p(text('maya@jo'))));
    canonical(doc(p(mention('jo'), text('x'))), doc(p(text('@jox'))));
    canonical(doc(p(mention('a'), mention('b'))), doc(p(text('@a@b'))));
  });

  it('a mention followed by sentence punctuation stays', () => {
    const d = doc(p(text('hi '), mention('jo'), text('.')));
    canonical(d, d);
  });

  it('an invalid handle becomes text; user_id is not carried', () => {
    canonical(doc(p({ type: 'mention', attrs: { handle: 'a b' } })), doc(p(text('@a b'))));
    canonical(
      doc(
        p({
          type: 'mention',
          attrs: { handle: 'jo', user_id: '0190c5e0-aaaa-7bbb-8ccc-0123456789ab' },
        }),
      ),
      doc(p(mention('jo'))),
    );
  });
});

describe('attributes and blocks', () => {
  it('attributes at their default are omitted; block ids are kept', () => {
    canonical(
      doc(
        node('heading', [text('a')], { level: 1, id: 'abc' }),
        node('orderedList', [node('listItem', [p(text('b'))])], { start: 1 }),
        node('callout', [p(text('c'))], { variant: 'info' }),
        node('codeBlock', [text('d')], { language: null }),
      ),
      doc(
        node('heading', [text('a')], { id: 'abc' }),
        node('orderedList', [node('listItem', [p(text('b'))])]),
        node('callout', [p(text('c'))]),
        node('codeBlock', [text('d')]),
      ),
    );
  });

  it('a task item that is only an empty paragraph stays (written `- [ ]`)', () => {
    const d = doc(
      node('taskList', [
        node('taskItem', [p()]),
        node('taskItem', [p(text('x'))], { checked: true }),
      ]),
    );
    canonical(d, d);
  });

  it('a code block language that cannot be an info string is dropped', () => {
    canonical(
      doc(node('codeBlock', [text('x')], { language: 'a b' })),
      doc(node('codeBlock', [text('x')])),
    );
  });

  it('a details summary is plain, one-line text', () => {
    canonical(
      doc(
        node('details', [
          node('detailsSummary', [text('A\nB', 'bold')]),
          node('detailsContent', [p(), p(text('x'))]),
        ]),
      ),
      doc(
        node('details', [
          node('detailsSummary', [text('A B')]),
          node('detailsContent', [p(text('x'))]),
        ]),
      ),
    );
  });

  it('tabs in code inside a list item become four spaces (marked expands them)', () => {
    canonical(
      doc(node('bulletList', [node('listItem', [p(text('a')), node('codeBlock', [text('\tx')])])])),
      doc(
        node('bulletList', [node('listItem', [p(text('a')), node('codeBlock', [text('    x')])])]),
      ),
    );
    const top = doc(node('codeBlock', [text('\tx')]));
    canonical(top, top);
  });

  it('an image alt, caption and file name are single lines', () => {
    const id = '0190c5e0-aaaa-7bbb-8ccc-0123456789ab';
    canonical(
      doc(
        node('harnessImage', undefined, { file_id: id, alt: ' a\nb ', caption: '\n' }),
        node('harnessFile', undefined, { file_id: id, name: 'x\ny' }),
      ),
      doc(
        node('harnessImage', undefined, { file_id: id, alt: 'a b' }),
        node('harnessFile', undefined, { file_id: id, name: 'x y' }),
      ),
    );
  });

  it('inside a table cell, code with a backslash before a pipe loses its code mark', () => {
    canonical(
      doc(node('table', [row(header(text('a\\|b', 'code')))])),
      doc(node('table', [row(header(text('a\\|b')))])),
    );
  });
});

describe('the parser output', () => {
  it('is canonical: canonicalizeDoc(parse(md)) = parse(md)', () => {
    for (const md of ['*  a  *\n\n- x\n\n- y', '| a |\n| - |\n| x |', '> [!NOTE]\n>\n> x  \n> y']) {
      const parsed = parseMarkdown(md);
      expect(canonicalizeDoc(parsed)).toEqual(parsed);
    }
  });
});
