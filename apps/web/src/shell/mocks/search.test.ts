import { describe, expect, it } from 'vitest';
import { createMockSearchProvider } from './search';

const admin = { role: 'admin' as const, dataClasses: ['dc:crm.pii'] };
const provider = createMockSearchProvider({ delayMs: 0, user: admin });

describe('mock search provider (ADR-0011 shape)', () => {
  it('returns groups of items with ref, kind, title, highlights and chip', async () => {
    const { groups } = await provider.search('pricing');
    expect(groups.length).toBeGreaterThan(0);
    for (const group of groups) {
      expect(group.total_estimate).toBeGreaterThanOrEqual(group.items.length);
      for (const item of group.items) {
        expect(item.kind).toBe(group.kind);
        expect(item.ref).toMatch(/^[A-Z]{1,4}-\d+/);
        expect(Array.isArray(item.highlights.title)).toBe(true);
        expect(Array.isArray(item.highlights.snippet)).toBe(true);
        expect(item.chip).toHaveProperty('status');
      }
    }
  });

  it('caps every group at limit', async () => {
    const { groups } = await provider.search('a', { limit: 2 });
    expect(groups.length).toBeGreaterThan(0);
    for (const g of groups) expect(g.items.length).toBeLessThanOrEqual(2);
    const total = groups.find((g) => g.total_estimate > 2);
    expect(total?.items).toHaveLength(2);
  });

  it('defaults to 5 items per group', async () => {
    const { groups } = await provider.search('e');
    for (const g of groups) expect(g.items.length).toBeLessThanOrEqual(5);
  });

  it('filters kinds', async () => {
    const { groups } = await provider.search('a', { kinds: ['task'] });
    expect(groups.map((g) => g.kind)).toEqual(['task']);
  });

  it('returns UTF-16 highlight ranges that index the title, with an emoji before the match', async () => {
    const { groups } = await provider.search('rocket');
    const item = groups.flatMap((g) => g.items).find((i) => i.title.includes('🚀'));
    if (!item) throw new Error('fixture needs a title with an emoji before "rocket"');
    expect(item.highlights.title).toHaveLength(1);
    const [start, end] = item.highlights.title[0] ?? [0, 0];
    expect(item.title.slice(start, end).toLowerCase()).toBe('rocket');
    // The emoji is two UTF-16 units, so a code-point index would be off by one.
    expect(start).toBe(item.title.toLowerCase().indexOf('rocket'));
    expect(Array.from(item.title.slice(0, start)).length).toBeLessThan(start);
  });

  it('finds campaigns in their own group, after people (CM2 R8)', async () => {
    const { groups } = await provider.search('webinar');
    const group = groups.find((g) => g.kind === 'campaign');
    expect(group?.items.map((i) => i.ref)).toEqual(['MC-3']);
    expect(group?.items[0]).toMatchObject({
      title: 'Webinar: Reports without spreadsheets',
      subtitle: 'Webinar · Live',
      chip: { status: 'live' },
    });
    const all = await provider.search('a');
    expect(all.groups.at(-1)?.kind).toBe('campaign');
  });

  it('returns no groups for an empty query', async () => {
    expect((await provider.search('')).groups).toEqual([]);
  });

  it('rejects with an AbortError when aborted before and during the delay', async () => {
    const slow = createMockSearchProvider({ delayMs: 50, user: admin });
    const pre = new AbortController();
    pre.abort();
    await expect(slow.search('a', { signal: pre.signal })).rejects.toMatchObject({
      name: 'AbortError',
    });
    const c = new AbortController();
    const pending = slow.search('a', { signal: c.signal });
    c.abort();
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
  });

  it('takes the delay per call', async () => {
    const started = performance.now();
    await provider.search('a', { delayMs: 40 });
    expect(performance.now() - started).toBeGreaterThanOrEqual(35);
  });

  describe('caller-aware (ADR-0008 rule 4)', () => {
    const member = { role: 'member' as const, dataClasses: [] as string[] };
    const guest = { role: 'guest' as const, dataClasses: [] as string[] };
    const titles = (r: Awaited<ReturnType<typeof provider.search>>) =>
      r.groups.flatMap((g) => g.items.map((i) => i.title));

    it('a member without the data class does not get gated hits or their count', async () => {
      const p = createMockSearchProvider({ delayMs: 0, user: member });
      const found = await p.search('Kestrel');
      expect(titles(found)).not.toContain('Kestrel Robotics');
      expect(found.groups.find((g) => g.kind === 'company')).toBeUndefined();
      const all = await p.search('a', { limit: 1 });
      const company = all.groups.find((g) => g.kind === 'company');
      expect(company).toBeUndefined();
    });

    it('a guest does not see CRM entities', async () => {
      const p = createMockSearchProvider({ delayMs: 0, user: guest });
      const found = await p.search('Halcyon');
      expect(found.groups.map((g) => g.kind)).not.toContain('company');
      expect(titles(found)).not.toContain('Halcyon Pay');
    });

    it('the holder of the data class still finds them, and total_estimate counts only readable hits', async () => {
      expect(titles(await provider.search('Kestrel'))).toContain('Kestrel Robotics');
      const p = createMockSearchProvider({ delayMs: 0, user: member });
      const withClass = await provider.search('.example');
      const without = await p.search('.example');
      expect(withClass.groups.find((g) => g.kind === 'company')?.total_estimate).toBe(3);
      expect(without.groups.find((g) => g.kind === 'company')).toBeUndefined();
    });
  });
});
