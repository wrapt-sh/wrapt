import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { validateDoc } from './index.ts';

const para = (text: string, extra: object = {}) => ({
  type: 'paragraph',
  content: [{ type: 'text', text, ...extra }],
});
const doc = (...content: object[]) => ({ type: 'doc', content });

function rejected(json: unknown, mention: string) {
  const result = validateDoc(json);
  expect(result.ok).toBe(false);
  if (!result.ok) expect(result.error).toContain(mention);
}

describe('validateDoc accepts', () => {
  it('a document using nodes, marks and attributes of every kind', () => {
    const result = validateDoc(
      doc(
        {
          type: 'heading',
          attrs: { level: 2, id: 'abc123def4' },
          content: [{ type: 'text', text: 'T' }],
        },
        para('bold', {
          marks: [{ type: 'bold' }, { type: 'link', attrs: { href: 'https://wrapt.example' } }],
        }),
        {
          type: 'paragraph',
          content: [
            { type: 'entityRef', attrs: { ref: 'T-205', label: null } },
            { type: 'text', text: ' ' },
            { type: 'mention', attrs: { handle: 'maya', user_id: null } },
          ],
        },
        {
          type: 'bulletList',
          content: [{ type: 'listItem', content: [{ type: 'paragraph' }] }],
        },
        {
          type: 'table',
          content: [
            {
              type: 'tableRow',
              content: [{ type: 'tableHeader', content: [{ type: 'paragraph' }] }],
            },
          ],
        },
        {
          type: 'details',
          content: [
            { type: 'detailsSummary', content: [{ type: 'text', text: 'More' }] },
            { type: 'detailsContent', content: [{ type: 'paragraph' }] },
          ],
        },
        { type: 'callout', attrs: { variant: 'warning' }, content: [{ type: 'paragraph' }] },
        { type: 'entityCard', attrs: { ref: 'T-205' } },
        { type: 'childPage', attrs: { note_id: 'N-12' } },
        {
          type: 'harnessImage',
          attrs: { file_id: '0190f0c2-1c2e-7a3b-8d4e-5f6a7b8c9d0e', alt: 'a' },
        },
        {
          type: 'harnessFile',
          attrs: { file_id: '0190f0c2-1c2e-7a3b-8d4e-5f6a7b8c9d0e', name: 'a.pdf', size: 12 },
        },
        { type: 'horizontalRule' },
      ),
    );
    expect(result).toEqual({ ok: true });
  });

  it('an empty paragraph document', () => {
    expect(validateDoc(doc({ type: 'paragraph' }))).toEqual({ ok: true });
  });
});

describe('validateDoc rejects', () => {
  it('an unknown node type, naming it', () => {
    rejected(doc({ type: 'bogusNode' }), 'bogusNode');
  });

  it('an unknown mark, naming it', () => {
    rejected(doc(para('x', { marks: [{ type: 'sparkle' }] })), 'sparkle');
  });

  it('an unknown node attribute, naming it', () => {
    rejected(doc({ type: 'paragraph', attrs: { shiny: true } }), 'shiny');
  });

  it('an unknown mark attribute, naming it', () => {
    rejected(
      doc(
        para('x', {
          marks: [{ type: 'link', attrs: { href: 'https://wrapt.example', title: 't' } }],
        }),
      ),
      'title',
    );
  });

  it('a known node in the wrong place (a listItem at top level)', () => {
    rejected(doc({ type: 'listItem', content: [{ type: 'paragraph' }] }), 'listItem');
  });

  it('a bulletList with a paragraph child', () => {
    rejected(doc({ type: 'bulletList', content: [{ type: 'paragraph' }] }), 'bulletList');
  });

  it('a table cell with a heading', () => {
    rejected(
      doc({
        type: 'table',
        content: [
          { type: 'tableRow', content: [{ type: 'tableCell', content: [{ type: 'heading' }] }] },
        ],
      }),
      'tableCell',
    );
  });

  it('a non-UUID file_id', () => {
    rejected(doc({ type: 'harnessImage', attrs: { file_id: 'not-a-uuid' } }), 'file_id');
    rejected(
      doc({ type: 'harnessFile', attrs: { file_id: '../../etc/passwd', name: 'x' } }),
      'file_id',
    );
  });

  it('a missing required attribute', () => {
    rejected(doc({ type: 'entityCard' }), 'ref');
  });

  it('an attribute of the wrong type', () => {
    rejected(doc({ type: 'heading', attrs: { level: 'two' } }), 'level');
    rejected(
      doc({ type: 'callout', attrs: { variant: 'sparkly' }, content: [{ type: 'paragraph' }] }),
      'variant',
    );
  });

  it('a document that is not a doc node, and non-objects', () => {
    rejected({ type: 'paragraph' }, 'doc');
    rejected(null, 'object');
    rejected('text', 'object');
  });
});

describe('fixtures', () => {
  const root = new URL('../../fixtures/markdown/', import.meta.url).pathname;
  const cases = existsSync(root)
    ? readdirSync(root, { withFileTypes: true }).filter((e) => e.isDirectory())
    : [];

  it('every fixture expected.json validates (none yet before T5)', () => {
    for (const entry of cases) {
      const file = join(root, entry.name, 'expected.json');
      if (!existsSync(file)) continue;
      const result = validateDoc(JSON.parse(readFileSync(file, 'utf8')));
      expect(result, entry.name).toEqual({ ok: true });
    }
  });
});
