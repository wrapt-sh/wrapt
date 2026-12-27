import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { createRng } from '../testing/index.ts';
import type { InlineNode, TextBlock } from '../model/text.ts';
import { getPlainText } from '../model/text.ts';
import {
  blocksToMarkdown,
  fragmentToMarkdown,
  inlineToMarkdown,
  markdownToBlocks,
  setFragmentFromMarkdown,
} from './markdown.ts';

function para(...content: InlineNode[]): TextBlock {
  return { kind: 'paragraph', content };
}

function txt(
  text: string,
  marks?: { bold?: true; italic?: true; strike?: true; link?: string },
): InlineNode {
  return marks ? { kind: 'text', text, marks } : { kind: 'text', text };
}

describe('markdown to blocks', () => {
  it('reads the marks', () => {
    expect(markdownToBlocks('a **b** *c* ~~d~~ e')).toEqual([
      para(
        txt('a '),
        txt('b', { bold: true }),
        txt(' '),
        txt('c', { italic: true }),
        txt(' '),
        txt('d', { strike: true }),
        txt(' e'),
      ),
    ]);
  });

  it('reads nested marks and the triple star', () => {
    expect(markdownToBlocks('***x*** **a *b* c**')).toEqual([
      para(
        txt('x', { bold: true, italic: true }),
        txt(' '),
        txt('a ', { bold: true }),
        txt('b', { bold: true, italic: true }),
        txt(' c', { bold: true }),
      ),
    ]);
  });

  it('reads links, also around marks, and unescapes the url', () => {
    expect(markdownToBlocks('[a **b**](https://x.example/p\\(1\\))')).toEqual([
      para(
        txt('a ', { link: 'https://x.example/p(1)' }),
        txt('b', { bold: true, link: 'https://x.example/p(1)' }),
      ),
    ]);
  });

  it('treats a bracket without a url as text', () => {
    expect(markdownToBlocks('[not a link] and [x](')).toEqual([para(txt('[not a link] and [x]('))]);
  });

  it('reads chips', () => {
    expect(markdownToBlocks('see [[T-12]] now')).toEqual([
      para(txt('see '), { kind: 'ref', ref: 'T-12', label: 'T-12' }, txt(' now')),
    ]);
  });

  it('reads bullet lists and merges adjacent items into one list', () => {
    expect(markdownToBlocks('intro\n- one\n- **two**\n\n- three')).toEqual([
      para(txt('intro')),
      { kind: 'bulletList', items: [[txt('one')], [txt('two', { bold: true })]] },
      para(),
      { kind: 'bulletList', items: [[txt('three')]] },
    ]);
  });

  it('gives no blocks for the empty string and accepts CRLF', () => {
    expect(markdownToBlocks('')).toEqual([]);
    expect(markdownToBlocks('a\r\nb')).toEqual([para(txt('a')), para(txt('b'))]);
  });

  it('keeps escaped markers as text', () => {
    expect(markdownToBlocks('2 \\* 3 \\~~ \\[x\\] \\- y \\\\')).toEqual([
      para(txt('2 * 3 ~~ [x] - y \\')),
    ]);
  });
});

describe('blocks to markdown', () => {
  it('writes the marks, merging runs with equal marks', () => {
    const md = inlineToMarkdown([
      txt('a '),
      txt('b', { bold: true }),
      txt('c', { bold: true }),
      txt(' d', { bold: true, italic: true }),
      txt(' e', { strike: true }),
    ]);
    expect(md).toBe('a **bc* d***~~ e~~');
    expect(inlineToMarkdown([txt('b', { bold: true, italic: true })])).toBe('***b***');
  });

  it('writes links outermost and escapes the url', () => {
    expect(
      inlineToMarkdown([txt('a', { bold: true, link: 'https://x.example/(1)' }), txt('b')]),
    ).toBe('[**a**](https://x.example/\\(1\\))b');
  });

  it('writes chips, falling back to the label for a ref that cannot be a chip', () => {
    expect(inlineToMarkdown([{ kind: 'ref', ref: 'T-1', label: 'Fix it' }])).toBe('[[T-1]]');
    expect(inlineToMarkdown([{ kind: 'ref', ref: 'a]b', label: 'Odd' }])).toBe('Odd');
  });

  it('escapes markers and a paragraph that would read as a bullet', () => {
    expect(
      blocksToMarkdown([para(txt('2 * 3 [x] ~ \\')), para(txt('- not a bullet')), para(txt('-'))]),
    ).toBe('2 \\* 3 \\[x\\] \\~ \\\\\n\\- not a bullet\n\\-');
  });

  it('writes lists as dash lines', () => {
    expect(
      blocksToMarkdown([
        { kind: 'bulletList', items: [[txt('a')], [txt('- b')]] },
        para(txt('end')),
      ]),
    ).toBe('- a\n- - b\nend');
  });
});

describe('fragments', () => {
  it('writes Markdown into a fragment and reads it back', () => {
    const doc = new Y.Doc();
    const fragment = doc.getXmlFragment('tx');
    const md = 'Hello **bold** and [[T-1]]\n- a\n- b *i*\n\n[link](https://x.example)';
    setFragmentFromMarkdown(fragment, md);
    expect(fragmentToMarkdown(fragment)).toBe(md);
    expect(getPlainText(fragment)).toBe('Hello bold and T-1\na\nb i\n\nlink');
  });
});

describe('round trip', () => {
  it('is stable for random blocks (seeded)', () => {
    const rng = createRng(20261031);
    const pick = <T>(list: readonly T[]): T => list[Math.floor(rng() * list.length)] as T;
    const alphabet = ['a', 'b', ' ', '*', '~', '[', ']', '(', ')', '\\', '-', '_', 'x', '1'];
    const makeText = (): string => {
      let s = '';
      const n = 1 + Math.floor(rng() * 6);
      for (let i = 0; i < n; i += 1) s += pick(alphabet);
      return s;
    };
    const makeInline = (): InlineNode[] => {
      const nodes: InlineNode[] = [];
      const n = Math.floor(rng() * 5);
      for (let i = 0; i < n; i += 1) {
        if (rng() < 0.15) {
          nodes.push({ kind: 'ref', ref: `T-${Math.floor(rng() * 90)}`, label: 'x' });
        } else {
          const marks: { bold?: true; italic?: true; strike?: true; link?: string } = {};
          if (rng() < 0.3) marks.bold = true;
          if (rng() < 0.3) marks.italic = true;
          if (rng() < 0.2) marks.strike = true;
          if (rng() < 0.2) marks.link = `https://x.example/${pick(['a', '(b)', 'c d', '\\e'])}`;
          nodes.push(txt(makeText(), marks));
        }
      }
      return nodes;
    };
    const plain = (nodes: readonly InlineNode[]): string =>
      nodes
        .map((node) => (node.kind === 'text' ? node.text.replace(/\n/g, ' ') : node.ref))
        .join('');
    for (let round = 0; round < 300; round += 1) {
      const blocks: TextBlock[] = [];
      const count = 1 + Math.floor(rng() * 4);
      for (let b = 0; b < count; b += 1) {
        if (rng() < 0.3) {
          blocks.push({ kind: 'bulletList', items: [makeInline(), makeInline()] });
        } else {
          blocks.push({ kind: 'paragraph', content: makeInline() });
        }
      }
      const md = blocksToMarkdown(blocks);
      const parsed = markdownToBlocks(md);
      expect(blocksToMarkdown(parsed)).toBe(md);
      // The visible text survives too.
      const textOf = (list: readonly TextBlock[]): string[] =>
        list.flatMap((block) =>
          block.kind === 'paragraph' ? [plain(block.content)] : block.items.map(plain),
        );
      const expected = textOf(blocks);
      const got = textOf(parsed);
      // Adjacent equal-looking runs and chips only differ by label; compare the joined text.
      expect(got.join('\n')).toBe(expected.join('\n'));
    }
  });
});
