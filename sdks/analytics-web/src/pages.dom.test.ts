import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@wrapt/analytics-core';
import { makeRig, type Rig } from './testing.ts';

const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
const full = { mode: 'full', version: 1 } as const;
let rig: Rig;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-26T10:00:00Z'));
});
afterEach(() => {
  rig.dispose();
  vi.useRealTimers();
  Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
  delete (window as unknown as { scrollY?: number }).scrollY;
  delete (document.documentElement as unknown as { scrollHeight?: number }).scrollHeight;
});

const pages = (r: Rig): Message[] => r.messages().filter((m) => m.type === 'page');
const leaves = (r: Rig): Message[] => r.messages().filter((m) => m.event === '$pageleave');
const setVisibility = (v: 'hidden' | 'visible'): void => {
  Object.defineProperty(document, 'visibilityState', { configurable: true, value: v });
  document.dispatchEvent(new Event('visibilitychange'));
};

describe('pageview on load', () => {
  it('sends a page message with properties and context.page', async () => {
    document.title = 'Pricing';
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, url: '/pricing?plan=pro' });
    await rig.hx.flush();
    const [m] = rig.messages() as [Message];
    expect(m.type).toBe('page');
    const page = { path: '/pricing', search: '?plan=pro', title: 'Pricing', referrer: '' };
    expect(m.properties).toMatchObject(page);
    expect((m.properties as { url: string }).url).toMatch(/\/pricing\?plan=pro$/);
    expect(m.context.page).toMatchObject(page);
    expect(m.context.library).toEqual({
      name: '@wrapt/analytics-web',
      version: expect.any(String) as string,
    });
    expect(m.context.harness).toEqual({ source: 'web' });
    expect(m.context.screen).toEqual({
      width: expect.any(Number) as number,
      height: expect.any(Number) as number,
    });
    expect(m.context.locale).toBe(navigator.language);
  });

  it('adds release, environment, namespace, source app and the webdriver hint', async () => {
    rig = makeRig({
      policy: full,
      webdriver: true,
      init: { mode: 'app', release: 'r1', environment: 'staging', namespace: 'acme' },
    });
    await rig.hx.flush();
    expect(rig.messages()[0]?.context.harness).toEqual({
      source: 'app',
      namespace: 'acme',
      release: 'r1',
      environment: 'staging',
      webdriver: true,
    });
  });

  it('puts UTM, ref and every click id into context.campaign of every message of the page load', async () => {
    const ids = [
      'gclid',
      'gbraid',
      'wbraid',
      'msclkid',
      'fbclid',
      'li_fat_id',
      'ttclid',
      'twclid',
      'rdt_cid',
    ];
    const q = ids.map((k) => `${k}=${k}-1`).join('&');
    rig = makeRig({
      policy: full,
      url: `/?utm_source=news&utm_medium=email&utm_campaign=launch&utm_term=t&utm_content=c&ref=friend&${q}`,
    });
    rig.hx.track('a');
    window.history.pushState(null, '', '/next');
    rig.hx.track('b');
    await rig.hx.flush();
    const expected = {
      source: 'news',
      medium: 'email',
      name: 'launch',
      term: 't',
      content: 'c',
      ref: 'friend',
      click_ids: Object.fromEntries(ids.map((k) => [k, `${k}-1`])),
    };
    expect(rig.messages().length).toBeGreaterThanOrEqual(5);
    for (const m of rig.messages()) expect(m.context.campaign).toEqual(expected);
  });

  it('has no campaign without parameters', async () => {
    rig = makeRig({ policy: full, url: '/?q=1' });
    await rig.hx.flush();
    expect(rig.messages()[0]?.context).not.toHaveProperty('campaign');
  });
});

describe('SPA routes', () => {
  it('sends $pageleave of the old page, then a page for the new one, with the previous url as referrer', async () => {
    rig = makeRig({ policy: full, url: '/a' });
    await vi.advanceTimersByTimeAsync(3000);
    window.history.pushState(null, '', '/b');
    await rig.hx.flush();
    const msgs = rig.messages();
    expect(msgs.map((m) => m.event ?? m.type)).toEqual(['page', '$pageleave', 'page']);
    expect(msgs[1]?.context.page?.path).toBe('/a');
    expect(msgs[2]?.context.page?.path).toBe('/b');
    expect(msgs[2]?.context.page?.referrer).toMatch(/\/a$/);
  });

  it('handles replaceState and popstate', async () => {
    rig = makeRig({ policy: full, url: '/a' });
    await vi.advanceTimersByTimeAsync(2000);
    window.history.replaceState(null, '', '/r');
    await vi.advanceTimersByTimeAsync(2000);
    window.dispatchEvent(new PopStateEvent('popstate')); // same url again, after the 1 s window
    await rig.hx.flush();
    expect(pages(rig).map((m) => m.context.page?.path)).toEqual(['/a', '/r', '/r']);
  });

  it('suppresses a duplicate url within 1 s', async () => {
    rig = makeRig({ policy: full, url: '/a' });
    window.history.pushState(null, '', '/b');
    window.history.pushState(null, '', '/b');
    window.history.replaceState(null, '', '/b');
    await rig.hx.flush();
    expect(pages(rig).map((m) => m.context.page?.path)).toEqual(['/a', '/b']);
  });

  it('ignores hash changes unless hashRouting is on', async () => {
    rig = makeRig({ policy: full, url: '/a' });
    window.history.pushState(null, '', '/a#x');
    window.dispatchEvent(new HashChangeEvent('hashchange'));
    await rig.hx.flush();
    expect(pages(rig)).toHaveLength(1);
    rig.dispose();

    rig = makeRig({ policy: full, url: '/a', init: { hashRouting: true } });
    window.history.pushState(null, '', '/a#x');
    await rig.hx.flush();
    expect(pages(rig).map((m) => m.context.page?.url?.endsWith('#x'))).toEqual([false, true]);
  });
});

describe('$pageleave', () => {
  it('reports engaged time that pauses while hidden, and scroll depth', async () => {
    rig = makeRig({ policy: full, url: '/a' });
    Object.defineProperty(document.documentElement, 'scrollHeight', {
      configurable: true,
      value: 2000,
    });
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 500 });
    await vi.advanceTimersByTimeAsync(3000);
    Object.defineProperty(window, 'scrollY', { configurable: true, value: 500 });
    window.dispatchEvent(new Event('scroll'));
    Object.defineProperty(window, 'scrollY', { configurable: true, value: 0 });
    window.dispatchEvent(new Event('scroll')); // max stays 50
    setVisibility('hidden');
    rig.beacon.result = false;
    await vi.advanceTimersByTimeAsync(60_000); // hidden: not engaged
    setVisibility('visible');
    await vi.advanceTimersByTimeAsync(2000);
    window.history.pushState(null, '', '/b');
    await rig.hx.flush();
    const all = leaves(rig);
    expect(all).toHaveLength(2);
    expect(all[0]?.properties).toEqual({ engaged_ms: 3000, scroll_depth: 50 });
    expect(all[1]?.properties).toEqual({ engaged_ms: 2000, scroll_depth: 25 });
  });

  it('is sent once per page on unload', async () => {
    rig = makeRig({ policy: full });
    await vi.advanceTimersByTimeAsync(1500);
    setVisibility('hidden');
    window.dispatchEvent(new Event('pagehide'));
    await rig.hx.flush();
    expect(leaves(rig)).toHaveLength(1);
    expect(leaves(rig)[0]?.properties).toMatchObject({ engaged_ms: 1500, scroll_depth: 0 });
  });
});
