import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { NAV, type NavConfig } from '@/shell/nav.config';
import { usePaletteStore } from '@/shell/palette/store';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

/** `NAV` plus the old override line: Loops as a tab of Threads (the generic tab placement). */
const AS_TAB: NavConfig = {
  ...NAV,
  overrides: { ...NAV.overrides, loops: { placement: 'tab', parent: 'threads', order: 20 } },
};

const modules = () => within(screen.getByRole('navigation', { name: 'Modules' }));
const heading = () => document.querySelector<HTMLElement>('[data-view-heading]');

interface Observed {
  topMenu: string[];
  activeOnLoops: string | undefined;
  viewTitle: string | undefined;
  viewTabs: string[];
  /** Pathnames reached by each way of getting to Loops. */
  urls: { gl: string; palette: string; ref: string };
  paletteEntry: string;
}

async function observe(nav: NavConfig): Promise<Observed> {
  const user = userEvent.setup();
  const services = () => createFixtureServices({ role: 'admin', nav });

  // The module rail, the active item, the view bar, and `g l`.
  const app = await renderApp('/tasks', { services: services() });
  const topMenu = modules()
    .getAllByRole('link')
    .map((a) => a.textContent);
  await user.keyboard('gl');
  await waitFor(() => {
    expect(app.router.state.location.pathname).toBe('/loops');
  });
  const gl = app.router.state.location.pathname;
  await waitFor(() => {
    expect(heading()).toHaveFocus();
  });
  const active = modules()
    .getAllByRole('link')
    .find((a) => a.getAttribute('aria-current') === 'page');
  const viewTitle = heading()?.textContent.trim();
  const tabsNav = screen.queryByRole('navigation', { name: `${viewTitle ?? ''} sections` });
  const viewTabs = tabsNav
    ? within(tabsNav)
        .getAllByRole('link')
        .map((a) => a.textContent)
    : [];
  cleanup();

  // The palette's Loops entry.
  const second = await renderApp('/tasks', { services: services() });
  await user.keyboard('{Control>}k{/Control}');
  const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
  await user.type(box, 'loops');
  const entry = await screen.findByRole('option', { name: /Go to .*Loops/ });
  const paletteEntry = entry.textContent;
  await user.click(entry);
  await waitFor(() => {
    expect(second.router.state.location.pathname).toBe('/loops');
  });
  const palette = second.router.state.location.pathname;
  cleanup();

  // /r/L-3.
  const third = await renderApp('/r/L-3', { services: services() });
  await waitFor(() => {
    expect(third.router.state.location.pathname).toBe('/loops/L-3');
  });
  const ref = third.router.state.location.pathname;
  cleanup();

  return {
    topMenu,
    activeOnLoops: active?.textContent,
    viewTitle,
    viewTabs,
    urls: { gl, palette, ref },
    paletteEntry,
  };
}

describe('Loops placement (journey)', () => {
  it('@SHL-FR-02 Loops is in the module rail after Threads with the default NAV', async () => {
    const seen = await observe(NAV);
    const at = seen.topMenu.indexOf('Loops');
    expect(at).toBeGreaterThan(seen.topMenu.indexOf('Threads'));
    expect(seen.topMenu[at + 1]).toBe('Tasks');
    expect(seen.activeOnLoops).toBe('Loops');
    expect(seen.viewTitle).toBe('Loops');
    expect(seen.viewTabs).toEqual([]);
    expect(seen.paletteEntry).toContain('Go to Loops');
    expect(seen.paletteEntry).not.toContain('›');
  });

  it('@SHL-FR-02 an override line still puts Loops under Threads', async () => {
    const seen = await observe(AS_TAB);
    expect(seen.topMenu).not.toContain('Loops');
    expect(seen.topMenu).toContain('Threads');
    expect(seen.activeOnLoops).toBe('Threads');
    expect(seen.viewTitle).toBe('Threads');
    expect(seen.viewTabs).toContain('Loops');
    expect(seen.paletteEntry).toContain('Go to Threads › Loops');
  });

  it('@SHL-FR-02 every URL is identical in both placements', async () => {
    const asTab = await observe(AS_TAB);
    const inMenu = await observe(NAV);
    expect(inMenu.urls).toEqual(asTab.urls);
    expect(asTab.urls).toEqual({ gl: '/loops', palette: '/loops', ref: '/loops/L-3' });
  });
});
