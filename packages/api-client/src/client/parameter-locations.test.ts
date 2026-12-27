import { describe, expect, it } from 'vitest';
import type { operations } from '../generated/schema';

// Query DTOs once generated as `in: path` (audit A3-3). `tsc` compiles this file, so a parameter
// typed under `path` instead of `query` fails the build here.
describe('generated parameter locations', () => {
  it('keeps the merge-preview survivor in the query, not the path', () => {
    const company: operations['companies_merge_preview']['parameters'] = {
      path: { key: 'C-1' },
      query: { into: 'C-2' },
    };
    const person: operations['people_merge_preview']['parameters'] = {
      path: { key: 'P-1' },
      query: { into: 'P-2' },
    };
    expect([Object.keys(company.path), Object.keys(person.path)]).toEqual([['key'], ['key']]);
  });

  it('types the timeline paging as optional query parameters', () => {
    const timeline: operations['companies_timeline']['parameters'] = { path: { key: 'C-1' } };
    expect(Object.keys(timeline.path)).toEqual(['key']);
  });
});
