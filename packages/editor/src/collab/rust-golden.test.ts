import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { jsonToYDoc, yDocToJSON, type DocJSON } from './ydoc.ts';

// The Rust converter's Yjs writer (`wrapt-doc-format`, WK2a; ADR-0033 Tests) must write documents
// that y-tiptap reads exactly as it reads its own writing. The Rust crate commits one full-state
// update per golden fixture (`crates/platform/doc-format/tests/fixtures/yjs/<case>.bin`, client id
// 1, regenerated with `WRAPT_REGENERATE_YJS=1`); this test decodes each one with y-tiptap and
// compares the result with y-tiptap's own round trip of the fixture's `expected.json`.
const FIXTURES = join(import.meta.dirname, '../../fixtures/markdown');
const BINS = join(import.meta.dirname, '../../../../crates/platform/doc-format/tests/fixtures/yjs');

const cases = existsSync(FIXTURES)
  ? readdirSync(FIXTURES, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .map((entry) => entry.name)
      .sort()
  : [];

describe('Yjs written by the Rust converter', () => {
  it('has a golden file for every fixture, and nothing else', () => {
    expect(cases.length).toBeGreaterThan(0);
    const bins = readdirSync(BINS)
      .filter((name) => name.endsWith('.bin'))
      .map((name) => name.slice(0, -'.bin'.length))
      .sort();
    expect(bins).toEqual(cases);
  });

  it.each(cases)('reads %s as y-tiptap reads its own writing', (name) => {
    const expected = JSON.parse(
      readFileSync(join(FIXTURES, name, 'expected.json'), 'utf8'),
    ) as DocJSON;
    const own = yDocToJSON(jsonToYDoc(expected, new Y.Doc()));

    const fromRust = new Y.Doc();
    Y.applyUpdate(fromRust, new Uint8Array(readFileSync(join(BINS, `${name}.bin`))));

    expect(yDocToJSON(fromRust)).toEqual(own);
  });
});
