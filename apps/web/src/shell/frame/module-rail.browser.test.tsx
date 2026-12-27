import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

beforeEach(async () => {
  await page.viewport(1440, 900);
});
afterEach(async () => {
  await page.viewport(1440, 900);
});

/** True when the whole box of `el` is inside the viewport. */
function inViewport(el: Element): boolean {
  const r = el.getBoundingClientRect();
  return (
    r.top >= 0 && r.left >= 0 && r.bottom <= window.innerHeight && r.right <= window.innerWidth
  );
}

describe('module rail at a short viewport (UR1)', () => {
  it('@SHL-FR-01 keeps every module link and the account trigger reachable at 1440x500', async () => {
    await page.viewport(1440, 500);
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const nav = screen.getByRole('navigation', { name: 'Modules' });
    const links = within(nav).getAllByRole('link');

    // The modules list does not fit, so it is the part that scrolls; the page does not.
    expect(getComputedStyle(nav).overflowY).toBe('auto');
    expect(nav.scrollHeight).toBeGreaterThan(nav.clientHeight);
    expect(screen.getByRole('banner').getBoundingClientRect().height).toBe(500);

    // Brand, search, Inbox and account keep their size and stay on screen.
    for (const fixed of [
      screen.getByRole('link', { name: 'Wrapt' }),
      screen.getByRole('button', { name: /^Search/ }),
      within(screen.getByRole('banner')).getByRole('link', { name: 'Inbox' }),
      screen.getByRole('button', { name: /^Account menu/ }),
    ]) {
      expect(inViewport(fixed)).toBe(true);
    }

    // Every module link can be scrolled to, focused and stays inside the rail's box.
    const railBox = screen.getByRole('banner').getBoundingClientRect();
    for (const link of links) {
      link.scrollIntoView({ block: 'nearest' });
      link.focus();
      expect(link).toHaveFocus();
      expect(inViewport(link)).toBe(true);
      expect(link.getBoundingClientRect().bottom).toBeLessThanOrEqual(railBox.bottom);
    }

    // The account trigger is reachable with the keyboard from the last module.
    const user = userEvent.setup();
    (links.at(-1) as HTMLElement).focus();
    await user.tab();
    expect(within(screen.getByRole('banner')).getByRole('link', { name: 'Inbox' })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole('button', { name: /^Account menu/ })).toHaveFocus();
    expect(inViewport(screen.getByRole('button', { name: /^Account menu/ }))).toBe(true);
  });

  it('@SHL-FR-01 shows the tooltip on keyboard focus', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const user = userEvent.setup();
    // Skip link, brand, search, then the first module.
    for (let i = 0; i < 4; i++) await user.tab();
    expect(document.activeElement).toHaveAccessibleName('Home');
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Home');
  });
});
