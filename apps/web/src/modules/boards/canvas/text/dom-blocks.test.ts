import type { TextBlock } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { blocksToDom, caretOffset, domToBlocks, placeCaret, safeHref } from './dom-blocks';

function html(markup: string): HTMLElement {
  const root = document.createElement('div');
  root.innerHTML = markup;
  return root;
}

const para = (...content: Extract<TextBlock, { kind: 'paragraph' }>['content']): TextBlock => ({
  kind: 'paragraph',
  content,
});

describe('domToBlocks (what the browser makes of typing)', () => {
  it('reads one text node as a paragraph', () => {
    expect(domToBlocks(html('hello'))).toEqual([para({ kind: 'text', text: 'hello' })]);
  });

  it('reads divs, paragraphs and br as lines', () => {
    expect(domToBlocks(html('<div>one</div><div><br></div><p>three</p>'))).toEqual([
      para({ kind: 'text', text: 'one' }),
      para(),
      para({ kind: 'text', text: 'three' }),
    ]);
    expect(domToBlocks(html('one<br>two'))).toEqual([
      para({ kind: 'text', text: 'one' }),
      para({ kind: 'text', text: 'two' }),
    ]);
    // A trailing br is the browser's placeholder, not a line.
    expect(domToBlocks(html('<div>one<br></div>'))).toEqual([para({ kind: 'text', text: 'one' })]);
  });

  it('reads bold, italic, strike and links, nested', () => {
    const blocks = domToBlocks(
      html(
        '<div>a <b>b<i>c</i></b> <s>d</s> <a href="https://example.com/x">e</a> <strong>f</strong><em>g</em><del>h</del></div>',
      ),
    );
    expect(blocks).toEqual([
      para(
        { kind: 'text', text: 'a ' },
        { kind: 'text', text: 'b', marks: { bold: true } },
        { kind: 'text', text: 'c', marks: { bold: true, italic: true } },
        { kind: 'text', text: ' ' },
        { kind: 'text', text: 'd', marks: { strike: true } },
        { kind: 'text', text: ' ' },
        { kind: 'text', text: 'e', marks: { link: 'https://example.com/x' } },
        { kind: 'text', text: ' ' },
        { kind: 'text', text: 'f', marks: { bold: true } },
        { kind: 'text', text: 'g', marks: { italic: true } },
        { kind: 'text', text: 'h', marks: { strike: true } },
      ),
    ]);
  });

  it('reads a bullet list and groups consecutive items', () => {
    expect(
      domToBlocks(html('<div>top</div><ul><li>a</li><li><b>b</b></li></ul><div>end</div>')),
    ).toEqual([
      para({ kind: 'text', text: 'top' }),
      {
        kind: 'bulletList',
        items: [
          [{ kind: 'text', text: 'a' }],
          [{ kind: 'text', text: 'b', marks: { bold: true } }],
        ],
      },
      para({ kind: 'text', text: 'end' }),
    ]);
  });

  it('drops unsafe links, styles and unknown tags but keeps their text', () => {
    expect(
      domToBlocks(
        html(
          '<div><a href="javascript:alert(1)">x</a><span style="color:red">y</span><font>z</font></div>',
        ),
      ),
    ).toEqual([para({ kind: 'text', text: 'xyz' })]);
  });

  it('turns non-breaking spaces and newlines in text into spaces', () => {
    expect(domToBlocks(html('<div>a b\nc</div>'))).toEqual([para({ kind: 'text', text: 'a b c' })]);
  });

  it('keeps a chip as a ref', () => {
    expect(
      domToBlocks(
        html(
          '<div>see <span data-ref="T-1" data-label="Fix" contenteditable="false">Fix</span></div>',
        ),
      ),
    ).toEqual([para({ kind: 'text', text: 'see ' }, { kind: 'ref', ref: 'T-1', label: 'Fix' })]);
  });

  it('is an empty paragraph for an empty editor', () => {
    expect(domToBlocks(html(''))).toEqual([para()]);
  });
});

describe('blocksToDom', () => {
  const blocks: TextBlock[] = [
    para(
      { kind: 'text', text: 'plain ' },
      { kind: 'text', text: 'bold', marks: { bold: true, italic: true } },
      { kind: 'text', text: 'site', marks: { link: 'https://example.com/a' } },
      { kind: 'ref', ref: 'T-1', label: 'Fix' },
    ),
    para(),
    { kind: 'bulletList', items: [[{ kind: 'text', text: 'one', marks: { strike: true } }]] },
  ];

  it('builds divs, a placeholder br for an empty line, marks and a list', () => {
    const root = document.createElement('div');
    blocksToDom(root, blocks);
    expect(root.children).toHaveLength(3);
    expect(root.children[0]?.tagName).toBe('DIV');
    expect(root.querySelector('strong em')?.textContent).toBe('bold');
    expect(root.querySelector('a')?.getAttribute('href')).toBe('https://example.com/a');
    expect(root.querySelector('a')?.getAttribute('rel')).toBe('noopener noreferrer');
    expect(root.querySelector('[data-ref="T-1"]')?.getAttribute('contenteditable')).toBe('false');
    expect(root.children[1]?.innerHTML).toBe('<br>');
    expect(root.querySelector('ul li s')?.textContent).toBe('one');
  });

  it('round-trips through domToBlocks', () => {
    const root = document.createElement('div');
    blocksToDom(root, blocks);
    expect(domToBlocks(root)).toEqual(blocks);
  });

  it('builds one empty line for no blocks', () => {
    const root = document.createElement('div');
    blocksToDom(root, []);
    expect(root.children).toHaveLength(1);
  });
});

describe('safeHref', () => {
  it('allows http, https, mailto and relative links only', () => {
    expect(safeHref('https://example.com')).toBe('https://example.com');
    expect(safeHref(' http://example.com/a ')).toBe('http://example.com/a');
    expect(safeHref('mailto:ana@example.com')).toBe('mailto:ana@example.com');
    expect(safeHref('/boards/B-1')).toBe('/boards/B-1');
    expect(safeHref('javascript:alert(1)')).toBeUndefined();
    expect(safeHref('data:text/html,x')).toBeUndefined();
    expect(safeHref('')).toBeUndefined();
    expect(safeHref(null)).toBeUndefined();
  });
});

describe('caret offsets', () => {
  it('saves the caret as a character offset and places it again after a rebuild', () => {
    document.body.replaceChildren();
    const root = document.createElement('div');
    document.body.append(root);
    blocksToDom(root, [
      para({ kind: 'text', text: 'hello' }),
      para({ kind: 'text', text: 'world' }),
    ]);
    placeCaret(root, 7);
    expect(caretOffset(root)).toBe(7);
    blocksToDom(root, [
      para({ kind: 'text', text: 'hello' }),
      para({ kind: 'text', text: 'brave world' }),
    ]);
    placeCaret(root, 7);
    expect(caretOffset(root)).toBe(7);
    const selection = window.getSelection();
    expect(selection?.anchorNode?.textContent).toBe('brave world');
    expect(selection?.anchorOffset).toBe(2);
  });

  it('has no caret when the selection is elsewhere', () => {
    document.body.replaceChildren();
    const root = document.createElement('div');
    const other = document.createElement('p');
    other.textContent = 'x';
    document.body.append(root, other);
    window.getSelection()?.collapse(other, 0);
    expect(caretOffset(root)).toBeUndefined();
  });
});
