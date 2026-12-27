import { describe, expect, it } from 'vitest';
import { BLOCK_ID_TYPES, generateID, getWraptSchema, registry } from './index.ts';

describe('generateID', () => {
  it('returns 10 characters of [0-9a-z]', () => {
    for (let i = 0; i < 500; i++) expect(generateID()).toMatch(/^[0-9a-z]{10}$/);
  });

  it('does not repeat in a small sample', () => {
    const ids = new Set(Array.from({ length: 2000 }, () => generateID()));
    expect(ids.size).toBe(2000);
  });

  it('uses every symbol of the alphabet over a large sample', () => {
    const seen = new Set(Array.from({ length: 300 }, () => generateID()).join(''));
    expect(seen.size).toBe(36);
  });
});

describe('block ids', () => {
  it('every block type in the registry has an id attribute, and no other node does', () => {
    const withId = registry.nodes.filter((n) => 'id' in n.attrs).map((n) => n.name);
    expect(withId.sort()).toEqual([...BLOCK_ID_TYPES].sort());
    for (const name of BLOCK_ID_TYPES) {
      const attr = registry.nodes.find((n) => n.name === name)?.attrs['id'];
      expect(attr, name).toEqual({ type: 'string|null', default: null });
    }
  });

  it('every block-level content node of the schema carries an id (cells and rows do not)', () => {
    const schema = getWraptSchema();
    for (const type of Object.values(schema.nodes)) {
      const isBlock = type.isBlock && type.name !== 'doc';
      const exempt = ['tableRow', 'tableCell', 'tableHeader', 'detailsSummary', 'detailsContent'];
      if (isBlock && !exempt.includes(type.name)) {
        expect(type.spec.attrs?.['id'], type.name).toBeDefined();
      }
    }
  });

  it('ids default to null', () => {
    const para = getWraptSchema().nodes['paragraph']?.create();
    expect(para?.attrs['id']).toBeNull();
  });
});
