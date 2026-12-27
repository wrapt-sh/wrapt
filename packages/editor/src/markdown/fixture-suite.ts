import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { validateDoc } from '../schema/validate.ts';
import { canonicalizeDoc } from './canonicalize.ts';
import { parseMarkdown } from './parse.ts';
import { serializeMarkdown } from './serialize.ts';
import { FIXTURES_DIR, loadFixtures, stripNotRepresented, type FixtureCase } from './test-utils.ts';
import type { DocNode } from './types.ts';

/**
 * The golden fixtures (`fixtures/markdown/<case>/`), run in Node (`fixtures.test.ts`) and in jsdom
 * (`fixtures.dom.test.ts`). Every case asserts, modulo block ids and the attributes Markdown does
 * not carry (plan D6):
 *   parse(input ?? canonical) = expected      serialize(expected) = canonical      parse(canonical) = expected
 * and when the case has an `input.json` (a document outside the canonical domain):
 *   canonicalizeDoc(input.json) = expected    serialize(input.json) = canonical
 */

/** One case per fallback row of plan 4.3, the ADR-0027 shared set and the cases 4.3 lists. */
export const REQUIRED_CASES = [
  // every node, mark and attribute
  'node-paragraph',
  'node-hard-break',
  'node-heading-levels',
  'node-blockquote-nested',
  'node-bullet-list-nested',
  'node-ordered-list-start',
  'node-ordered-list-nested',
  'node-task-list',
  'node-code-block',
  'node-code-block-no-language',
  'node-code-block-long-fence',
  'node-horizontal-rule',
  'node-table-aligned',
  'node-table-inline-and-breaks',
  'node-details',
  'node-details-nested',
  'node-callout-note',
  'node-callout-tip',
  'node-callout-warning',
  'node-callout-caution',
  'node-callout-blocks',
  'node-entity-ref',
  'node-mention',
  'node-entity-card',
  'node-child-page',
  'node-harness-image',
  'node-harness-file',
  'mark-bold-italic-strike',
  'mark-underline-highlight',
  'mark-code',
  'mark-link',
  'mark-nesting-rank',
  // nesting
  'nest-list-in-quote',
  'nest-list-in-callout',
  'nest-list-in-details',
  'nest-quote-in-list',
  'nest-code-in-list',
  'nest-table-in-details',
  // ADR-0027 shared set
  'adr-0027-shared-set',
  // code and chips
  'code-block-whitespace',
  'code-span-edges',
  'code-bold',
  'code-linked',
  'chip-label-pipe',
  'chip-label-pipe-in-cell',
  // one per fallback row of 4.3
  'fb-list-bullets-and-delimiters',
  'fb-heading-setext-and-levels',
  'fb-thematic-breaks',
  'fb-code-fence-and-indent',
  'fb-underscore-emphasis',
  'fb-trailing-spaces-break',
  'fb-autolink-url',
  'fb-autolink-www',
  'fb-autolink-email',
  'fb-link-title-and-reference',
  'fb-link-disallowed-protocol',
  'fb-link-relative-equal-text',
  'fb-image-external',
  'fb-harness-file-inline',
  'fb-raw-html-literal',
  'fb-html-comment-literal',
  'fb-id-marker-ignored',
  'fb-details-open',
  'fb-alert-unknown-kind',
  'fb-harness-view-fence',
  'fb-wrapt-fence-invalid-body',
  'fb-footnote-math-deflist',
  'fb-chip-grammar-rejected',
  'fb-table-ragged',
  'fb-adjacent-lists',
  'fb-empty-paragraphs-and-edges',
  'fb-json-table-merged-headerless',
  'fb-json-table-mixed-align',
  'fb-json-chip-label-rejected',
  'fb-json-edge-spaces-and-breaks',
  // JSON-first: syntax-like unmarked text, reserved fences, code
  'jf-tilde',
  'jf-autolink-text',
  'jf-mention-text',
  'jf-chip-text',
  'jf-highlight-underline-text',
  'jf-html-text',
  'jf-line-start-markers',
  'jf-entities-and-escapes',
  'jf-line-start-after-break',
  'jf-underscore',
  'jf-bang-bracket',
  'jf-less-than',
  'jf-delimiter-row-lookalike',
  'jf-ordered-marker',
  'jf-cell-pipe',
  'jf-cell-link-pipe',
  'jf-heading-trailing-hash',
  'fb-mention-in-code-and-urls',
  'fb-mention-grammar',
  'fb-escaped-at-literal',
  'jf-code-block-embed-lookalike',
  'fb-json-embed-code-block',
  'fb-json-code-line-break',
  'fb-json-link-disallowed',
];

function same(got: DocNode, want: DocNode): void {
  expect(stripNotRepresented(got)).toEqual(stripNotRepresented(want));
}

/** Runs the assertions of one case; throws on the first that fails. */
export function checkFixture(c: FixtureCase, caseDir = join(FIXTURES_DIR, c.name)): void {
  // expected.json is a valid document in the canonical domain, with no block ids
  expect(validateDoc(c.expected)).toEqual({ ok: true });
  expect(canonicalizeDoc(c.expected)).toEqual(c.expected);
  expect(JSON.stringify(c.expected)).not.toContain('"id"');
  // the three assertions
  same(parseMarkdown(c.input ?? c.canonical), c.expected);
  expect(serializeMarkdown(c.expected)).toBe(c.canonical);
  same(parseMarkdown(c.canonical), c.expected);
  // a document outside the domain
  const jsonPath = join(caseDir, 'input.json');
  if (existsSync(jsonPath)) {
    const input = JSON.parse(readFileSync(jsonPath, 'utf8')) as DocNode;
    same(canonicalizeDoc(input), c.expected);
    expect(serializeMarkdown(input)).toBe(c.canonical);
  }
}

export function defineFixtureSuite(environment: string): void {
  const cases = loadFixtures();
  describe(`golden fixtures in ${environment}`, () => {
    it('ran every required case', () => {
      const names = new Set(cases.map((c) => c.name));
      expect(REQUIRED_CASES.filter((name) => !names.has(name))).toEqual([]);
      expect(cases.length).toBeGreaterThanOrEqual(REQUIRED_CASES.length);
    });

    it.each(cases.map((c) => [c.name, c] as const))('%s', (_name, c) => {
      checkFixture(c);
    });
  });
}
