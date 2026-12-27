import { describe, expect, it } from 'vitest';
import type { CurrentUser } from '../user';
import { createMockRefResolver } from './resolver';

const user = (role: CurrentUser['role'], dataClasses: string[] = []): CurrentUser => ({
  id: `u-${role}`,
  name: 'Test User',
  handle: `@${role}`,
  role,
  dataClasses,
});
const admin = user('admin', ['dc:crm.pii']);
const member = user('member');
const guest = user('guest');

describe('mock ref resolver (ADR-0008 states)', () => {
  const resolver = (u: CurrentUser) => createMockRefResolver({ user: u });

  it('resolves an active task with a url inside the app', async () => {
    const r = await resolver(member).resolve('T-205');
    expect(r).toMatchObject({
      ref: 'T-205',
      canonical_ref: 'T-205',
      state: 'active',
      module: 'tasks',
      entity_type: 'task',
      url: '/tasks/T-205',
    });
    expect(r.title).toBeTruthy();
  });

  it('resolves a campaign key for every role, with the page as its url (CM2 R8)', async () => {
    for (const u of [admin, member, guest]) {
      expect(await resolver(u).resolve('MC-1')).toMatchObject({
        ref: 'MC-1',
        state: 'active',
        module: 'campaigns',
        entity_type: 'campaign',
        title: 'Thought leadership: dev-tool bloggers',
        chip_state: 'live',
        url: '/campaigns/MC-1',
      });
    }
    expect((await resolver(member).resolve('MC-99')).state).toBe('unavailable');
  });

  it('resolves a deleted task without a url, restorable', async () => {
    const r = await resolver(member).resolve('T-12');
    expect(r).toMatchObject({ ref: 'T-12', state: 'deleted', can_restore: true });
  });

  it('returns restricted for a member without dc:crm.pii: kind and module, no title', async () => {
    const r = await resolver(member).resolve('C-41');
    expect(r).toMatchObject({
      ref: 'C-41',
      state: 'restricted',
      module: 'crm',
      entity_type: 'company',
      title: null,
      url: null,
    });
  });

  it('returns active for an admin holding the data class', async () => {
    expect((await resolver(admin).resolve('C-41')).state).toBe('active');
  });

  it('returns unavailable for a guest, identical to a nonexistent key', async () => {
    const real = await resolver(guest).resolve('C-41');
    const missing = await resolver(guest).resolve('C-99999');
    expect(real.state).toBe('unavailable');
    expect({ ...real, ref: 'X' }).toEqual({
      ...missing,
      ref: 'X',
      canonical_ref: real.canonical_ref,
    });
    expect(real.title).toBeNull();
    expect(real.module).toBeNull();
    expect(real.entity_type).toBeNull();
  });

  it('merges C-912 into C-7', async () => {
    const r = await resolver(admin).resolve('C-912');
    expect(r).toMatchObject({ ref: 'C-912', state: 'merged', canonical_ref: 'C-7' });
  });

  it('resolves an alias to its target with redirected_from', async () => {
    const r = await resolver(member).resolve('OLD-41');
    expect(r).toMatchObject({
      ref: 'OLD-41',
      canonical_ref: 'M-41',
      state: 'active',
      redirected_from: 'OLD-41',
    });
  });

  it('resolves an external ref', async () => {
    const r = await resolver(admin).resolve('stripe:acme:cus_123');
    expect(r).toMatchObject({ state: 'active', module: 'revenue' });
    expect(r.url).toMatch(/^\/revenue\//);
  });

  it('answers unavailable for anything unknown or unparsable', async () => {
    for (const ref of ['ZZ-1', 'T-999999', 'nope', '']) {
      const r = await resolver(member).resolve(ref);
      expect(r.state).toBe('unavailable');
      expect(r.title).toBeNull();
    }
  });

  it('normalises case and drops anchors before looking up', async () => {
    expect((await resolver(member).resolve('t-205@00:05')).ref).toBe('T-205');
  });

  it('keeps the guard cases: a merge cycle and four bad urls', async () => {
    const r = resolver(admin);
    expect(await r.resolve('C-90')).toMatchObject({ state: 'merged', canonical_ref: 'C-91' });
    expect(await r.resolve('C-91')).toMatchObject({ state: 'merged', canonical_ref: 'C-90' });
    expect((await r.resolve('T-300')).url).toBe('https://evil.example/x');
    expect((await r.resolve('T-301')).url).toBe('//evil.example/x');
    expect((await r.resolve('T-302')).url).toBe('javascript:alert(1)');
    expect((await r.resolve('T-303')).url).toBe('/r/T-303');
    expect((await r.resolve('T-304')).url).toBe('/R/T-304');
    for (const ref of ['T-300', 'T-301', 'T-302', 'T-303', 'T-304']) {
      expect((await r.resolve(ref)).state).toBe('active');
    }
  });

  it('rejects with an AbortError when the signal aborts, before and during the delay', async () => {
    const slow = createMockRefResolver({ user: member, delayMs: 50 });
    const pre = new AbortController();
    pre.abort();
    await expect(slow.resolve('T-205', { signal: pre.signal })).rejects.toMatchObject({
      name: 'AbortError',
    });
    const during = new AbortController();
    const pending = slow.resolve('T-205', { signal: during.signal });
    during.abort();
    await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
  });

  it('honours the delay option', async () => {
    const slow = createMockRefResolver({ user: member, delayMs: 40 });
    const started = performance.now();
    await slow.resolve('T-205');
    expect(performance.now() - started).toBeGreaterThanOrEqual(35);
  });

  it('can be told to fail, for the error view', async () => {
    const broken = createMockRefResolver({ user: member, fail: () => new Error('boom') });
    await expect(broken.resolve('T-205')).rejects.toThrow('boom');
  });
});
