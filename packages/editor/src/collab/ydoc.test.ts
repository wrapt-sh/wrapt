import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { getWraptSchema, registry } from '../schema/index.ts';
import { jsonToYDoc, XML_FIELD, yDocToJSON, type DocJSON } from './ydoc.ts';

type J = Record<string, unknown>;
const text = (value: string, ...marks: J[]): J =>
  marks.length > 0 ? { type: 'text', text: value, marks } : { type: 'text', text: value };
const node = (type: string, attrs: J | null, ...content: J[]): J => ({
  type,
  ...(attrs === null ? {} : { attrs }),
  ...(content.length > 0 ? { content } : {}),
});
const doc = (...content: J[]): J => ({ type: 'doc', content });

/** The form `yDocToJSON` returns: every attribute present, like `Node.toJSON()`. */
const normal = (json: J): DocJSON => getWraptSchema().nodeFromJSON(json).toJSON() as DocJSON;

const FILE = '0192f3c4-7b1a-7c3e-8a52-3d1f6e9b4a70';

const inlineDoc = doc(
  node(
    'paragraph',
    { id: 'abc123def0' },
    text('plain '),
    text('bold', { type: 'bold' }),
    text(' '),
    text('italic', { type: 'italic' }),
    text(' '),
    text('under', { type: 'underline' }),
    text(' '),
    text('strike', { type: 'strike' }),
    text(' '),
    text('mark', { type: 'highlight' }),
    text(' '),
    text('code', { type: 'code' }),
    text(' '),
    text('linked', { type: 'link', attrs: { href: 'https://docs.example/a?b=c' } }),
    text(' '),
    text(
      'both',
      { type: 'bold' },
      { type: 'italic' },
      { type: 'link', attrs: { href: '/notes/N-12' } },
    ),
    node('hardBreak', null),
    node('entityRef', { ref: 'T-205', label: 'Fix the login' }),
    text(' '),
    node('entityRef', { ref: 'N-12' }),
    text(' '),
    node('mention', { handle: 'maya', user_id: null }),
  ),
  node('heading', { level: 2 }, text('Heading two')),
  node(
    'heading',
    { level: 3, id: 'h3h3h3h3h3' },
    text('Heading '),
    text('three', { type: 'bold' }),
  ),
  node('paragraph', null),
);

const listsDoc = doc(
  node('blockquote', null, node('paragraph', null, text('quoted'))),
  node(
    'bulletList',
    null,
    node(
      'listItem',
      null,
      node('paragraph', null, text('one')),
      node('bulletList', null, node('listItem', null, node('paragraph', null, text('nested')))),
    ),
    node('listItem', null, node('paragraph', null, text('two'))),
  ),
  node(
    'orderedList',
    { start: 3 },
    node('listItem', null, node('paragraph', null, text('three'))),
    node('listItem', null, node('paragraph', null, text('four'))),
  ),
  node(
    'taskList',
    null,
    node('taskItem', { checked: true }, node('paragraph', null, text('done'))),
    node('taskItem', { checked: false }, node('paragraph', null, text('open'))),
  ),
  node('codeBlock', { language: 'ts' }, text('const x = 1;\n  indented();')),
  node('codeBlock', null),
  node('horizontalRule', null),
);

const richDoc = doc(
  node(
    'table',
    null,
    node(
      'tableRow',
      null,
      node('tableHeader', { align: 'left' }, node('paragraph', null, text('Name'))),
      node(
        'tableHeader',
        { align: 'right', colwidth: [120] },
        node('paragraph', null, text('Count')),
      ),
    ),
    node(
      'tableRow',
      null,
      node('tableCell', { align: 'left' }, node('paragraph', null, text('A', { type: 'bold' }))),
      node('tableCell', { align: 'right' }, node('paragraph', null)),
    ),
  ),
  node(
    'details',
    null,
    node('detailsSummary', null, text('More')),
    node('detailsContent', null, node('paragraph', null, text('hidden'))),
  ),
  node('callout', { variant: 'danger' }, node('paragraph', null, text('careful'))),
  node('callout', { variant: 'success' }, node('paragraph', null, text('nice'))),
  node('entityCard', { ref: 'D-7', display: 'card' }),
  node('childPage', { note_id: 'N-31' }),
  node('harnessImage', { file_id: FILE, alt: 'A chart', caption: 'Q3', width: 480 }),
  node('harnessImage', { file_id: FILE }),
  node('harnessFile', { file_id: FILE, name: 'report.pdf', size: 20480 }),
);

const OWN: Record<string, J> = { inlineDoc, listsDoc, richDoc };

function names(json: unknown, found: { nodes: Set<string>; marks: Set<string> }): void {
  if (Array.isArray(json)) {
    for (const item of json) names(item, found);
  } else if (typeof json === 'object' && json !== null) {
    const record = json as J;
    if (typeof record['type'] === 'string') {
      found.nodes.add(record['type']);
    }
    for (const mark of (record['marks'] as J[] | undefined) ?? []) {
      found.marks.add(mark['type'] as string);
    }
    for (const child of (record['content'] as J[] | undefined) ?? []) names(child, found);
  }
}

function roundTrip(json: J): DocJSON {
  return yDocToJSON(jsonToYDoc(json, new Y.Doc()));
}

describe('jsonToYDoc and yDocToJSON', () => {
  it('uses the field "default"', () => {
    expect(XML_FIELD).toBe('default');
    const ydoc = jsonToYDoc(inlineDoc, new Y.Doc());
    expect(ydoc.getXmlFragment('default').length).toBeGreaterThan(0);
  });

  it.each(Object.entries(OWN))('round-trips %s', (_name, json) => {
    const expected = normal(json);
    expect(roundTrip(json)).toEqual(expected);
  });

  it('own documents cover every node and mark of the registry', () => {
    const found = { nodes: new Set<string>(), marks: new Set<string>() };
    for (const json of Object.values(OWN)) names(json, found);
    const missingNodes = registry.nodes.map((n) => n.name).filter((n) => !found.nodes.has(n));
    const missingMarks = registry.marks.map((m) => m.name).filter((m) => !found.marks.has(m));
    expect({ missingNodes, missingMarks }).toEqual({ missingNodes: [], missingMarks: [] });
  });

  it('keeps null attributes out of the Y.Doc and brings them back as defaults', () => {
    const ydoc = jsonToYDoc(doc(node('paragraph', null, text('x'))), new Y.Doc());
    const paragraph = ydoc.getXmlFragment('default').get(0) as Y.XmlElement;
    expect(paragraph.getAttributes()).toEqual({});
    expect(yDocToJSON(ydoc)).toEqual(normal(doc(node('paragraph', null, text('x')))));
  });

  it('replaces the content of the field when called again', () => {
    const ydoc = jsonToYDoc(inlineDoc, new Y.Doc());
    jsonToYDoc(doc(node('paragraph', null, text('second'))), ydoc);
    expect(yDocToJSON(ydoc)).toEqual(normal(doc(node('paragraph', null, text('second')))));
  });

  it('refuses JSON that does not fit the schema', () => {
    expect(() => jsonToYDoc(doc(node('bogusNode', null)), new Y.Doc())).toThrow();
  });

  it('keeps overlapping marks of different attribute sets apart', () => {
    const json = doc(
      node(
        'paragraph',
        null,
        text('ab', { type: 'link', attrs: { href: 'https://one.example' } }),
        text('cd', { type: 'link', attrs: { href: 'https://two.example' } }),
      ),
    );
    expect(roundTrip(json)).toEqual(normal(json));
  });

  const dir = join(import.meta.dirname, '../../fixtures/markdown');
  const fixtures = existsSync(dir)
    ? readdirSync(dir, { withFileTypes: true })
        .filter(
          (entry) => entry.isDirectory() && existsSync(join(dir, entry.name, 'expected.json')),
        )
        .map((entry) => entry.name)
    : [];

  it.runIf(fixtures.length > 0).each(fixtures)('round-trips the golden fixture %s', (name) => {
    const expected = JSON.parse(readFileSync(join(dir, name, 'expected.json'), 'utf8')) as J;
    expect(roundTrip(expected)).toEqual(normal(expected));
  });

  describe('a rejected replacement leaves the document untouched', () => {
    const seeded = (): Y.Doc => {
      const target = new Y.Doc();
      jsonToYDoc(doc(node('paragraph', { id: 'keep000001' }, text('keep me'))), target);
      return target;
    };

    it.each([
      ['an unknown node', doc(node('paragraph', null, text('new')), node('mystery', null))],
      [
        'an unknown attribute',
        doc(node('paragraph', { id: 'abc123def0', bogus: true }, text('new'))),
      ],
    ])('throws for %s and keeps the encoded state byte-identical', (_name, replacement) => {
      const target = seeded();
      const before = Y.encodeStateAsUpdate(target);
      expect(() => jsonToYDoc(replacement, target)).toThrow();
      expect(Y.encodeStateAsUpdate(target)).toEqual(before);
      expect(yDocToJSON(target)).toEqual(
        normal(doc(node('paragraph', { id: 'keep000001' }, text('keep me')))),
      );
    });

    it('still replaces the content with a valid document', () => {
      const target = seeded();
      const next = doc(node('paragraph', { id: 'next000002' }, text('fresh')));
      jsonToYDoc(next, target);
      expect(yDocToJSON(target)).toEqual(normal(next));
    });
  });
});
