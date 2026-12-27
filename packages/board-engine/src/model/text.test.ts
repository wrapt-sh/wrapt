import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { makeItem } from '../testing/index.ts';
import { createBoardDoc, getItems } from './doc.ts';
import { addItem } from './items.ts';
import type { InlineNode, TextBlock } from './text.ts';
import {
  blocksEqual,
  getPlainText,
  getRichText,
  normalizeBlocks,
  patchRichText,
  setPlainText,
  setRichText,
  textLength,
} from './text.ts';

function fragmentOf(text?: string): Y.XmlFragment {
  const doc = createBoardDoc();
  const id = addItem(doc, makeItem(text === undefined ? {} : { text }));
  const fragment = getItems(doc).get(id)?.get('tx');
  if (!(fragment instanceof Y.XmlFragment)) throw new Error('no fragment');
  return fragment;
}

describe('plain text', () => {
  it('round-trips a single line as one paragraph', () => {
    const fragment = fragmentOf('hello world');
    expect(fragment.length).toBe(1);
    const paragraph = fragment.get(0);
    expect(paragraph).toBeInstanceOf(Y.XmlElement);
    expect((paragraph as Y.XmlElement).nodeName).toBe('paragraph');
    expect(getPlainText(fragment)).toBe('hello world');
    expect(textLength(fragment)).toBe(11);
  });

  it('round-trips several lines and empty lines', () => {
    const fragment = fragmentOf();
    setPlainText(fragment, 'one\n\nthree');
    expect(fragment.length).toBe(3);
    expect(getPlainText(fragment)).toBe('one\n\nthree');
    setPlainText(fragment, '');
    expect(getPlainText(fragment)).toBe('');
    expect(fragment.length).toBe(1);
  });

  it('is empty for an item created without text', () => {
    expect(getPlainText(fragmentOf())).toBe('');
    expect(textLength(fragmentOf())).toBe(0);
  });

  it('edits a plain single line in place (fast path), keeping the text node', () => {
    const fragment = fragmentOf('hello world');
    const textNode = (fragment.get(0) as Y.XmlElement).get(0);
    setPlainText(fragment, 'hello brave new world');
    expect(getPlainText(fragment)).toBe('hello brave new world');
    expect((fragment.get(0) as Y.XmlElement).get(0)).toBe(textNode);
    setPlainText(fragment, 'world');
    expect(getPlainText(fragment)).toBe('world');
    setPlainText(fragment, 'world');
    expect(getPlainText(fragment)).toBe('world');
  });

  it('does not split surrogate pairs when diffing', () => {
    const fragment = fragmentOf('a\u{1F600}b');
    setPlainText(fragment, 'a\u{1F601}b');
    expect(getPlainText(fragment)).toBe('a\u{1F601}b');
  });

  it('merges concurrent edits of different words on the fast path', () => {
    const doc = createBoardDoc();
    const id = addItem(doc, makeItem({ text: 'alpha beta' }));
    const other = new Y.Doc();
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    const mine = getItems(doc).get(id)?.get('tx');
    const theirs = other.getMap<Y.Map<unknown>>('items').get(id)?.get('tx');
    if (!(mine instanceof Y.XmlFragment) || !(theirs instanceof Y.XmlFragment))
      throw new Error('x');
    setPlainText(mine, 'ALPHA beta');
    setPlainText(theirs, 'alpha BETA');
    Y.applyUpdate(doc, Y.encodeStateAsUpdate(other));
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    expect(getPlainText(mine)).toBe('ALPHA BETA');
    expect(getPlainText(theirs)).toBe('ALPHA BETA');
  });
});

describe('rich text', () => {
  const blocks: TextBlock[] = [
    {
      kind: 'paragraph',
      content: [
        { kind: 'text', text: 'plain ' },
        { kind: 'text', text: 'bold', marks: { bold: true } },
        { kind: 'text', text: ' ' },
        { kind: 'text', text: 'italic strike', marks: { italic: true, strike: true } },
        { kind: 'text', text: ' ' },
        { kind: 'text', text: 'site', marks: { link: 'https://example.com/a' } },
        { kind: 'ref', ref: 'T-205', label: 'Fix login' },
        { kind: 'text', text: ' end' },
      ],
    },
    {
      kind: 'bulletList',
      items: [[{ kind: 'text', text: 'first' }], [{ kind: 'ref', ref: 'N-3', label: '' }]],
    },
    { kind: 'paragraph', content: [] },
  ];

  it('round-trips marks, chips and bullet lists', () => {
    const fragment = fragmentOf();
    setRichText(fragment, blocks);
    expect(getRichText(fragment)).toEqual(blocks);
  });

  it('stores paragraphs, marks as text attributes and entityRef elements', () => {
    const fragment = fragmentOf();
    setRichText(fragment, blocks);
    const paragraph = fragment.get(0) as Y.XmlElement;
    expect(paragraph.nodeName).toBe('paragraph');
    const chip = paragraph.toArray().find((node) => node instanceof Y.XmlElement);
    expect(chip).toBeInstanceOf(Y.XmlElement);
    expect((chip as Y.XmlElement).nodeName).toBe('entityRef');
    expect((chip as Y.XmlElement).getAttribute('ref')).toBe('T-205');
    expect((chip as Y.XmlElement).getAttribute('label')).toBe('Fix login');
    const first = paragraph.get(0) as Y.XmlText;
    const delta = first.toDelta() as { insert: string; attributes?: Record<string, unknown> }[];
    expect(delta[1]).toEqual({ insert: 'bold', attributes: { bold: {} } });
    const list = fragment.get(1) as Y.XmlElement;
    expect(list.nodeName).toBe('bulletList');
    expect((list.get(0) as Y.XmlElement).nodeName).toBe('listItem');
    expect(((list.get(0) as Y.XmlElement).get(0) as Y.XmlElement).nodeName).toBe('paragraph');
  });

  it('projects plain text with chips as labels', () => {
    const fragment = fragmentOf();
    setRichText(fragment, blocks);
    expect(getPlainText(fragment)).toBe('plain bold italic strike siteFix login end\nfirst\nN-3\n');
    expect(textLength(fragment)).toBe(getPlainText(fragment).length);
  });

  it('replaces rich content with plain text', () => {
    const fragment = fragmentOf();
    setRichText(fragment, blocks);
    setPlainText(fragment, 'now plain');
    expect(getRichText(fragment)).toEqual([
      { kind: 'paragraph', content: [{ kind: 'text', text: 'now plain' }] },
    ]);
  });

  it('refuses a fragment that is not part of a document', () => {
    expect(() => {
      setPlainText(new Y.XmlFragment(), 'x');
    }).toThrow();
  });
});

describe('patchRichText', () => {
  const para = (...content: InlineNode[]): TextBlock => ({ kind: 'paragraph', content });
  const text = (value: string, marks?: { bold?: boolean; italic?: boolean }): InlineNode =>
    marks ? { kind: 'text', text: value, marks } : { kind: 'text', text: value };

  it('writes blocks into an empty fragment and reads them back', () => {
    const fragment = fragmentOf();
    const next: TextBlock[] = [
      para(text('plain '), text('bold', { bold: true })),
      { kind: 'bulletList', items: [[text('one')], [text('two')]] },
    ];
    patchRichText(fragment, next);
    expect(getRichText(fragment)).toEqual(next);
  });

  it('edits the text node in place and applies marks to the changed range only', () => {
    const fragment = fragmentOf('hello world');
    const node = (fragment.get(0) as Y.XmlElement).get(0);
    patchRichText(fragment, [para(text('hello '), text('brave', { bold: true }), text(' world'))]);
    expect((fragment.get(0) as Y.XmlElement).get(0)).toBe(node);
    expect(getRichText(fragment)).toEqual([
      para(text('hello '), text('brave', { bold: true }), text(' world')),
    ]);
    patchRichText(fragment, [para(text('hello brave world'))]);
    expect(getRichText(fragment)).toEqual([para(text('hello brave world'))]);
  });

  it('leaves the other paragraphs alone when one is split', () => {
    const fragment = fragmentOf();
    patchRichText(fragment, [para(text('first')), para(text('second')), para(text('third'))]);
    const first = fragment.get(0);
    const third = fragment.get(2);
    patchRichText(fragment, [
      para(text('first')),
      para(text('sec')),
      para(text('ond')),
      para(text('third')),
    ]);
    expect(fragment.get(0)).toBe(first);
    expect(fragment.get(3)).toBe(third);
    expect(getPlainText(fragment)).toBe('first\nsec\nond\nthird');
  });

  it('edits one list item in place and adds and removes items', () => {
    const fragment = fragmentOf();
    patchRichText(fragment, [{ kind: 'bulletList', items: [[text('a')], [text('b')]] }]);
    const list = fragment.get(0) as Y.XmlElement;
    const second = list.get(1);
    patchRichText(fragment, [{ kind: 'bulletList', items: [[text('a!')], [text('b')]] }]);
    expect(fragment.get(0)).toBe(list);
    expect(list.get(1)).toBe(second);
    patchRichText(fragment, [
      { kind: 'bulletList', items: [[text('a!')], [text('b')], [text('c')]] },
    ]);
    expect(getPlainText(fragment)).toBe('a!\nb\nc');
    patchRichText(fragment, [{ kind: 'bulletList', items: [[text('b')]] }]);
    expect(getPlainText(fragment)).toBe('b');
  });

  it('turns a paragraph into a list and back', () => {
    const fragment = fragmentOf('item');
    patchRichText(fragment, [{ kind: 'bulletList', items: [[text('item')]] }]);
    expect(getRichText(fragment)).toEqual([{ kind: 'bulletList', items: [[text('item')]] }]);
    patchRichText(fragment, [para(text('item'))]);
    expect(getRichText(fragment)).toEqual([para(text('item'))]);
  });

  it('rewrites a paragraph that holds a chip, keeping the chip', () => {
    const fragment = fragmentOf();
    const withChip = para(text('see '), { kind: 'ref', ref: 'T-1', label: 'Task' });
    setRichText(fragment, [withChip]);
    patchRichText(fragment, [para(text('look '), { kind: 'ref', ref: 'T-1', label: 'Task' })]);
    expect(getRichText(fragment)).toEqual([
      para(text('look '), { kind: 'ref', ref: 'T-1', label: 'Task' }),
    ]);
  });

  it('merges typing in two paragraphs of two peers', () => {
    const doc = createBoardDoc();
    const id = addItem(doc, makeItem());
    const other = new Y.Doc();
    const mine = getItems(doc).get(id)?.get('tx');
    if (!(mine instanceof Y.XmlFragment)) throw new Error('x');
    patchRichText(mine, [para(text('alpha')), para(text('beta'))]);
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    const theirs = other.getMap<Y.Map<unknown>>('items').get(id)?.get('tx');
    if (!(theirs instanceof Y.XmlFragment)) throw new Error('x');
    patchRichText(mine, [para(text('ALPHA')), para(text('beta'))]);
    patchRichText(theirs, [para(text('alpha')), para(text('BETA'))]);
    Y.applyUpdate(doc, Y.encodeStateAsUpdate(other));
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    expect(getPlainText(mine)).toBe('ALPHA\nBETA');
    expect(getPlainText(theirs)).toBe('ALPHA\nBETA');
  });

  it('merges concurrent word edits around a chip without duplicating anything', () => {
    const chip: InlineNode = { kind: 'ref', ref: 'T-1', label: 'Task' };
    const doc = createBoardDoc();
    const id = addItem(doc, makeItem());
    const mine = getItems(doc).get(id)?.get('tx');
    if (!(mine instanceof Y.XmlFragment)) throw new Error('x');
    patchRichText(mine, [para(text('alpha beta '), chip, text(' gamma delta'))]);
    const other = new Y.Doc();
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    const theirs = other.getMap<Y.Map<unknown>>('items').get(id)?.get('tx');
    if (!(theirs instanceof Y.XmlFragment)) throw new Error('x');
    patchRichText(mine, [para(text('ALPHA beta '), chip, text(' gamma delta'))]);
    patchRichText(theirs, [para(text('alpha beta '), chip, text(' gamma DELTA'))]);
    Y.applyUpdate(doc, Y.encodeStateAsUpdate(other));
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    const merged = [para(text('ALPHA beta '), chip, text(' gamma DELTA'))];
    expect(getRichText(mine)).toEqual(merged);
    expect(getRichText(theirs)).toEqual(merged);
  });

  it('normalizes and compares blocks regardless of run splits', () => {
    expect(blocksEqual([para(text('ab'))], [para(text('a'), text(''), text('b'))])).toBe(true);
    expect(blocksEqual([para(text('ab'))], [para(text('ab', { bold: true }))])).toBe(false);
    expect(normalizeBlocks([])).toEqual([para()]);
    expect(normalizeBlocks([{ kind: 'bulletList', items: [] }])).toEqual([para()]);
  });
});
