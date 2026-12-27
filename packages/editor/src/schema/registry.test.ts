import { getSchema } from '@tiptap/core';
import { Collaboration } from '@tiptap/extension-collaboration';
import { CollaborationCaret } from '@tiptap/extension-collaboration-caret';
import { UniqueID } from '@tiptap/extension-unique-id';
import { Awareness } from 'y-protocols/awareness';
import { Doc } from 'yjs';
import { describe, expect, it } from 'vitest';
import {
  BLOCK_ID_TYPES,
  generateID,
  getWraptSchema,
  wraptExtensions,
  PRESET_NAMES,
  PRESETS,
  dumpSchema,
  registry,
  type RegistryAttr,
  type RegistryMark,
  type RegistryNode,
} from './index.ts';
import { tablesExtensions } from './tables.ts';

/** The registry without the fields the ProseMirror schema cannot know. */
function stripped(entries: readonly (RegistryNode | RegistryMark)[]) {
  return entries.map((entry) => {
    const rest: Record<string, unknown> = { ...entry };
    delete rest['markdown'];
    delete rest['presets'];
    rest['attrs'] = Object.fromEntries(
      Object.entries(entry.attrs).map(([name, attr]) => {
        const spec: Record<string, unknown> = { ...attr };
        delete spec['type'];
        delete spec['values'];
        return [name, spec];
      }),
    );
    return rest;
  });
}

function byName<T extends { name?: unknown }>(items: T[]): T[] {
  return [...items].sort((a, b) => String(a.name).localeCompare(String(b.name)));
}

function collabExtensions() {
  const doc = new Doc();
  return [
    Collaboration.configure({ document: doc }),
    CollaborationCaret.configure({ provider: { awareness: new Awareness(doc) } }),
    UniqueID.configure({ types: [...BLOCK_ID_TYPES], generateID }),
  ];
}

const variants = {
  'the base set': () => wraptExtensions('note'),
  'the base set with the tables chunk': () =>
    wraptExtensions('note', { tables: tablesExtensions() }),
  'the full note set with collaboration': () =>
    wraptExtensions('note', { tables: tablesExtensions(), collab: collabExtensions() }),
};

describe('registry harness-doc v1', () => {
  it('names the schema and version', () => {
    expect(registry.schema).toBe('harness-doc');
    expect(registry.version).toBe(1);
  });

  for (const [label, build] of Object.entries(variants)) {
    it(`equals the dumped schema of ${label}`, () => {
      const dump = dumpSchema(getSchema(build()));
      expect(byName(dump.nodes)).toEqual(byName(stripped(registry.nodes)));
      // Mark order is the schema's mark rank: it is compared as written.
      expect(dump.marks).toEqual(stripped(registry.marks));
    });
  }

  it('every preset gives the same schema (D2: one schema)', () => {
    const reference = dumpSchema(getWraptSchema());
    for (const preset of PRESET_NAMES) {
      expect(dumpSchema(getSchema(wraptExtensions(preset)))).toEqual(reference);
    }
  });

  it('the Wrapt table and the tables chunk give identical node specs', () => {
    const base = getSchema(wraptExtensions('note')).nodes['table']?.spec;
    const chunk = getSchema(wraptExtensions('note', { tables: tablesExtensions() })).nodes['table']
      ?.spec;
    expect(base).toBeDefined();
    // Functions (toDOM, parseDOM getAttrs) are different closures; every data field must match.
    const data = (spec: object | undefined) =>
      Object.fromEntries(
        Object.entries(spec ?? {}).filter(([, v]) => typeof v !== 'function' && key(v)),
      );
    const key = (v: unknown) => !Array.isArray(v) || v.every((r) => typeof r !== 'object');
    expect(data(base)).toEqual(data(chunk));
    expect(Object.keys(base ?? {}).sort()).toEqual(Object.keys(chunk ?? {}).sort());
  });

  it('the collaboration variant drops UndoRedo', () => {
    const names = (extensions: ReturnType<typeof wraptExtensions>) => extensions.map((e) => e.name);
    expect(names(wraptExtensions('note'))).toContain('undoRedo');
    expect(names(wraptExtensions('note', { collab: collabExtensions() }))).not.toContain(
      'undoRedo',
    );
  });

  it('attribute defaults match the declared types', () => {
    const tokensOf = (attr: RegistryAttr) => attr.type.split('|');
    const kind = (value: unknown): string =>
      value === null ? 'null' : Array.isArray(value) ? 'array' : typeof value;
    for (const entry of [...registry.nodes, ...registry.marks]) {
      for (const [name, attr] of Object.entries(entry.attrs)) {
        if (!('default' in attr)) continue;
        expect(
          tokensOf(attr),
          `${entry.name}.${name} default ${JSON.stringify(attr.default)}`,
        ).toContain(kind(attr.default));
      }
    }
  });

  it('PRESETS equals the presets in the registry', () => {
    for (const entry of registry.nodes) {
      const expected = PRESET_NAMES.filter((p) => PRESETS[p].nodes.includes(entry.name));
      expect(entry.presets, `node ${entry.name}`).toEqual(expected);
    }
    for (const entry of registry.marks) {
      const expected = PRESET_NAMES.filter((p) => PRESETS[p].marks.includes(entry.name));
      expect(entry.presets, `mark ${entry.name}`).toEqual(expected);
    }
    for (const preset of PRESET_NAMES) {
      const { nodes, marks } = PRESETS[preset];
      expect(nodes.every((n) => registry.nodes.some((e) => e.name === n))).toBe(true);
      expect(marks.every((m) => registry.marks.some((e) => e.name === m))).toBe(true);
    }
  });

  it('lists the marks in the ADR-0033 rank order', () => {
    expect(registry.marks.map((m) => m.name)).toEqual([
      'link',
      'bold',
      'italic',
      'underline',
      'strike',
      'highlight',
      'code',
    ]);
  });

  it('keeps the code mark exclusive only with itself', () => {
    const code = getWraptSchema().marks['code'];
    const marks = Object.values(getWraptSchema().marks);
    expect(marks.filter((m) => code?.excludes(m)).map((m) => m.name)).toEqual(['code']);
  });
});
