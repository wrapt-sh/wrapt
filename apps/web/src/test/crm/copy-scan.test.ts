import { describe, expect, it } from 'vitest';

/*
 * CP2 removal (ADR-0111): the CRM screens carry no price per seat and no fixed "pilot" or
 * "seat" copy. The counted unit's wording comes from the pipeline (`pricing.unit_label`), the
 * currency from the pipeline, the figures from the server. This scans the module's own sources, as
 * the other boundary tests do.
 */

const sources = import.meta.glob<string>(
  [
    '../../modules/crm/**/*.{ts,tsx}',
    '!../../modules/crm/**/*.test.{ts,tsx}',
    '!../../modules/crm/**/*.stories.tsx',
  ],
  { query: '?raw', import: 'default', eager: true },
);

const PREFIX = '../../modules/crm/';

/** What may keep the words, and why. Everything else in the module must stay clear of them. */
const ALLOWED: Readonly<Record<string, string>> = {
  'manifest.ts': 'the stage glyph table is keyed by stage keys, which are data',
  'components/StageGlyph.tsx': 'the stage glyph table is keyed by stage keys, which are data',
  'components/CompaniesList.tsx': 'the "Seats" column head, the label of the seats field',
  'components/NewCompanyPills.tsx': 'the "Seats" pill, the label of the seats field',
  'components/CompanyProfile.tsx': 'the "Seats" and "Pilot started" rows, labels of custom fields',
  'refs.tsx': 'the hover card row, the label of the seats field',
};

const stripComments = (source: string): string =>
  source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:])\/\/.*$/gm, '$1');

/** The seat as the unit of a price or a count; `seats` is also a field name in the code, and "paid seats" a revenue figure. */
const WORDS = /\bpilots?\b|\b(?:per|of|\d+|\}) seats?\b|\bSeats\b/;

describe('CRM screen sources (CP2 removals)', () => {
  const files = Object.entries(sources)
    .map(([path, text]) => [path.slice(PREFIX.length), text] as const)
    // The Admin pricing screen belongs to the pricing section and is checked by its own tests.
    .filter(([path]) => !path.startsWith('admin/'));

  it('finds the module sources', () => {
    expect(files.length).toBeGreaterThan(40);
  });

  it('has no PRICE_PER_SEAT, in any form, in a non-test source', () => {
    const found = files.filter(([, text]) => /PRICE_PER_SEAT/.test(stripComments(text)));
    expect(found.map(([path]) => path)).toEqual([]);
  });

  it('has no quoteDollars and no flat "$80" price either', () => {
    const found = files.filter(([, text]) => /quoteDollars|\$80\b/.test(stripComments(text)));
    expect(found.map(([path]) => path)).toEqual([]);
  });

  it('has no hardcoded "pilot" or "seat" copy outside the documented data keys and labels', () => {
    const found = files
      .filter(([path]) => !(path in ALLOWED))
      .flatMap(([path, text]) =>
        stripComments(text)
          .split('\n')
          .filter((line) => WORDS.test(line))
          .map((line) => `${path}: ${line.trim()}`),
      );
    expect(found).toEqual([]);
  });

  it('keeps the allowlist honest: every allowed file still has such a word', () => {
    const idle = Object.keys(ALLOWED).filter((path) => {
      const entry = files.find(([name]) => name === path);
      return entry === undefined || !WORDS.test(stripComments(entry[1]));
    });
    expect(idle).toEqual([]);
  });
});
