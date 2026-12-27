import { readdirSync, readFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import type { DocMark, DocNode } from './types.ts';

/** Builders for hand-written documents in tests. */
export const text = (
  value: string,
  ...marks: (string | { type: string; attrs?: object })[]
): DocNode => ({
  type: 'text',
  text: value,
  ...(marks.length > 0
    ? { marks: marks.map((m) => (typeof m === 'string' ? { type: m } : m)) as DocMark[] }
    : {}),
});
export const link = (href: string) => ({ type: 'link', attrs: { href } });
export const p = (...content: DocNode[]): DocNode => ({
  type: 'paragraph',
  ...(content.length > 0 ? { content } : {}),
});
export const doc = (...content: DocNode[]): DocNode => ({ type: 'doc', content });
export const node = (
  type: string,
  content?: DocNode[],
  attrs?: Record<string, unknown>,
): DocNode => ({
  type,
  ...(attrs ? { attrs } : {}),
  ...(content ? { content } : {}),
});

/** Attributes Markdown does not carry (plan D6): block ids, image width, file size, column width. */
const NOT_REPRESENTED = new Set(['id', 'width', 'size', 'colwidth']);

/** The document without the attributes Markdown does not carry. */
export function stripNotRepresented<T>(value: T): T {
  if (Array.isArray(value)) return value.map(stripNotRepresented) as T;
  if (value !== null && typeof value === 'object') {
    const out: Record<string, unknown> = {};
    for (const [key, inner] of Object.entries(value as Record<string, unknown>)) {
      if (key === 'attrs' && inner !== null && typeof inner === 'object') {
        const attrs = Object.fromEntries(
          Object.entries(inner as Record<string, unknown>).filter(([k]) => !NOT_REPRESENTED.has(k)),
        );
        if (Object.keys(attrs).length > 0) out[key] = attrs;
      } else {
        out[key] = stripNotRepresented(inner);
      }
    }
    return out as T;
  }
  return value;
}

export const FIXTURES_DIR = join(import.meta.dirname, '..', '..', 'fixtures', 'markdown');

export interface FixtureCase {
  name: string;
  canonical: string;
  input: string | undefined;
  expected: DocNode;
}

/** Every golden case; throws on a case that lacks `canonical.md` or `expected.json`. */
export function loadFixtures(dir: string = FIXTURES_DIR): FixtureCase[] {
  return readdirSync(dir, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => {
      const caseDir = join(dir, entry.name);
      for (const required of ['canonical.md', 'expected.json']) {
        if (!existsSync(join(caseDir, required)))
          throw new Error(`fixture ${entry.name} lacks ${required}`);
      }
      const inputPath = join(caseDir, 'input.md');
      return {
        name: entry.name,
        canonical: readFileSync(join(caseDir, 'canonical.md'), 'utf8'),
        input: existsSync(inputPath) ? readFileSync(inputPath, 'utf8') : undefined,
        expected: JSON.parse(readFileSync(join(caseDir, 'expected.json'), 'utf8')) as DocNode,
      };
    })
    .sort((a, b) => a.name.localeCompare(b.name));
}

export interface HtmlCase {
  input: string;
  expected: DocNode;
}

/** The reviewed results for HTML-bearing inputs (read with fs: the same file runs in Node and jsdom). */
export function loadHtmlCases(): HtmlCase[] {
  return JSON.parse(
    readFileSync(join(import.meta.dirname, 'html-cases.json'), 'utf8'),
  ) as HtmlCase[];
}
