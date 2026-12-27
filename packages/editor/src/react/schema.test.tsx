import { getSchema } from '@tiptap/core';
import { describe, expect, it } from 'vitest';
import { dumpSchema, getWraptSchema, PRESET_NAMES, registry } from '../schema/index.ts';
import { tablesExtensions } from '../schema/tables.ts';
import { editorExtensions } from './extensions.ts';

describe('the component runs the registry schema', () => {
  for (const preset of PRESET_NAMES) {
    for (const withTables of [false, true]) {
      it(`${preset}${withTables ? ' with the tables chunk' : ''}: gating, node views and placeholder do not change the schema`, () => {
        const extensions = editorExtensions({
          preset,
          ...(withTables ? { tables: tablesExtensions() } : {}),
          placeholder: () => '',
          submit: () => false,
          escape: () => false,
          openRef: () => {},
        });
        const schema = getSchema(extensions);
        expect(dumpSchema(schema)).toEqual(dumpSchema(getWraptSchema()));
        expect(
          dumpSchema(schema)
            .nodes.map((n) => n.name)
            .sort(),
        ).toEqual(registry.nodes.map((n) => n.name).sort());
      });
    }
  }
});
