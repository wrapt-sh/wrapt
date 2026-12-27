import { describe, expect, it } from 'vitest';
import { validateDoc } from '../schema/validate.ts';
import { canonicalizeDoc } from './canonicalize.ts';
import { parseMarkdown } from './parse.ts';
import { serializeMarkdown } from './serialize.ts';
import { createRng, generateDoc } from './test-gen.ts';
import { doc, link, node, p, stripNotRepresented, text } from './test-utils.ts';
import type { DocNode } from './types.ts';

/**
 * Seeded round-trip properties (plan T4). Documents are random over the whole schema:
 *   in the canonical domain   parse(serialize(doc)) = doc                (modulo block ids, D6)
 *   anywhere in the schema    parse(serialize(doc)) = canonicalizeDoc(doc)
 * A failure prints the seed (re-run one case with `PROPERTY_SEED=<n>`), the document and the Markdown.
 */

const IN_DOMAIN = 1000;
const OUT_OF_DOMAIN = 500;

function report(
  kind: string,
  seed: number,
  doc: DocNode,
  markdown: string,
  extra: unknown,
): string {
  return `${kind} failed for seed ${String(seed)}\n--- document ---\n${JSON.stringify(doc)}\n--- markdown ---\n${markdown}\n--- got ---\n${JSON.stringify(extra)}`;
}

function check(seed: number, domain: 'in' | 'out') {
  const rng = createRng(seed);
  const raw = generateDoc(rng);
  const doc = domain === 'in' ? canonicalizeDoc(raw) : raw;
  const markdown = serializeMarkdown(doc);
  const parsed = parseMarkdown(markdown);
  const want = domain === 'in' ? doc : canonicalizeDoc(raw);
  expect(
    stripNotRepresented(parsed),
    report(
      domain === 'in' ? 'in-domain round trip' : 'out-of-domain round trip',
      seed,
      doc,
      markdown,
      parsed,
    ),
  ).toEqual(stripNotRepresented(want));
  // serialization is a function of the canonical document
  expect(
    serializeMarkdown(canonicalizeDoc(raw)),
    report('canonical serialization', seed, doc, markdown, ''),
  ).toBe(markdown);
  // and the Markdown is stable
  expect(serializeMarkdown(parsed), report('markdown stability', seed, doc, markdown, parsed)).toBe(
    markdown,
  );
}

const only = process.env['PROPERTY_SEED'];

describe('round-trip properties', () => {
  it('the generator makes valid documents and canonicalizeDoc is idempotent', () => {
    for (let seed = 1; seed <= 300; seed++) {
      const raw = generateDoc(createRng(seed));
      const checked = validateDoc(raw);
      expect(checked.ok, `seed ${String(seed)}: ${checked.ok ? '' : checked.error}`).toBe(true);
      const once = canonicalizeDoc(raw);
      expect(canonicalizeDoc(once), `seed ${String(seed)}`).toEqual(once);
      const again = validateDoc(once);
      expect(again.ok, `seed ${String(seed)}: ${again.ok ? '' : again.error}`).toBe(true);
    }
  });

  it(`${String(IN_DOMAIN)} documents in the canonical domain round-trip exactly`, () => {
    if (only !== undefined) {
      check(Number(only), 'in');
      return;
    }
    for (let seed = 1; seed <= IN_DOMAIN; seed++) check(seed, 'in');
  });

  it(`${String(OUT_OF_DOMAIN)} documents outside the domain round-trip to their canonical form`, () => {
    if (only !== undefined) {
      check(Number(only), 'out');
      return;
    }
    for (let seed = 10_001; seed <= 10_000 + OUT_OF_DOMAIN; seed++) check(seed, 'out');
  });
});

/** Rule gaps the seeded runs found (each was a failing seed before its fix). */
describe('regressions', () => {
  const roundTrips = (d: DocNode) => {
    const markdown = serializeMarkdown(d);
    expect(stripNotRepresented(parseMarkdown(markdown)), markdown).toEqual(
      stripNotRepresented(canonicalizeDoc(d)),
    );
  };

  it('a code span with backticks inside does not hide the strike that follows', () => {
    roundTrips(
      doc(p(text('wwww.x```<!x', 'code'), text('a.b 1. ok', 'strike'), text('|', 'code'))),
    );
  });

  it('a code span ending in a backslash does not hide the bold that follows', () => {
    roundTrips(
      doc(p(text(' ***Gamma\\', 'code'), text('snake_case', 'bold'), text('$x$', 'code'))),
    );
  });

  it('a < before a letter outside ASCII, with strike after it and a > later, is plain text', () => {
    roundTrips(
      doc(p(text('delta1<日本語é'), text('2024 + x', 'strike'), text('beta > q', 'bold'))),
    );
    roundTrips(doc(p(text('q <7', 'strike'), text('ok<summary> a'))));
  });

  it('a mention inside a link to a harness-file stays a mention in a paragraph', () => {
    const href = 'harness-file:0190c5e0-aaaa-7bbb-8ccc-0123456789ab';
    roundTrips(
      doc(
        p({
          type: 'mention',
          attrs: { handle: 'maya' },
          marks: [link(href), { type: 'underline' }],
        }),
      ),
    );
  });

  it('a link to a harness-file around plain text is a file block', () => {
    const href = 'harness-file:0190c5e0-aaaa-7bbb-8ccc-0123456789ab';
    roundTrips(doc(p(text('report', link(href), 'bold'))));
  });

  it('a `-:` line after a hard break would be a table delimiter row', () => {
    roundTrips(
      doc(p(text('a'), { type: 'hardBreak' }, text('-:'), { type: 'hardBreak' }, text('b'))),
    );
  });

  it('two lists separated only by an empty paragraph are one list', () => {
    const item = (t: string) => node('listItem', [p(text(t))]);
    roundTrips(doc(node('bulletList', [item('a')]), p(), node('bulletList', [item('b')])));
  });
});
