import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { checkFixture, defineFixtureSuite } from './fixture-suite.ts';
import { loadFixtures, type FixtureCase } from './test-utils.ts';

defineFixtureSuite('Node');

/** The suite must fail on a broken case, not skip it. */
describe('the fixture suite fails on broken cases', () => {
  const only = (c: FixtureCase | undefined): FixtureCase => {
    if (c === undefined) throw new Error('no case');
    return c;
  };
  const makeCase = (files: Record<string, string>) => {
    const root = mkdtempSync(join(tmpdir(), 'wrapt-fixtures-'));
    const dir = join(root, 'broken');
    mkdirSync(dir);
    for (const [name, content] of Object.entries(files)) writeFileSync(join(dir, name), content);
    return root;
  };
  const docJson = (...content: object[]) => JSON.stringify({ type: 'doc', content });
  const para = (t: string) => ({ type: 'paragraph', content: [{ type: 'text', text: t }] });

  it('a case without canonical.md or without expected.json', () => {
    expect(() => loadFixtures(makeCase({ 'expected.json': docJson(para('a')) }))).toThrow(
      /lacks canonical\.md/,
    );
    expect(() => loadFixtures(makeCase({ 'canonical.md': 'a\n' }))).toThrow(/lacks expected\.json/);
  });

  it('an expected.json outside the canonical domain', () => {
    const [c] = loadFixtures(
      makeCase({
        'canonical.md': 'a\n\nb\n',
        // an empty paragraph between blocks cannot be written in Markdown
        'expected.json': docJson(para('a'), { type: 'paragraph' }, para('b')),
      }),
    );
    expect(() => {
      checkFixture(only(c));
    }).toThrow();
  });

  it('a canonical.md that is not what serialize(expected) writes', () => {
    const [c] = loadFixtures(
      makeCase({
        'canonical.md': '* a\n',
        'expected.json': docJson({
          type: 'bulletList',
          content: [{ type: 'listItem', content: [para('a')] }],
        }),
      }),
    );
    expect(() => {
      checkFixture(only(c));
    }).toThrow();
  });

  it('an expected.json that is not a valid document', () => {
    const [c] = loadFixtures(
      makeCase({ 'canonical.md': 'a\n', 'expected.json': docJson({ type: 'nope' }) }),
    );
    expect(() => {
      checkFixture(only(c));
    }).toThrow();
  });
});
