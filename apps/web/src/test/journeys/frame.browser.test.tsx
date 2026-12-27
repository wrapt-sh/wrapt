import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

describe('frame in Chromium', () => {
  it('@SHL-FR-01 keeps focused content below both bars with scroll-padding-top on <html>', async () => {
    await renderApp('/');
    // --bar-h is 44 px (PRD-00); the rule reserves two bars.
    expect(getComputedStyle(document.documentElement).scrollPaddingTop).toBe('88px');
  });

  it('@SHL-FR-01 the skip link is hidden until focused, then visible, and reaches main', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks');
    const skip = screen.getByRole('link', { name: 'Skip to content' });
    expect(skip.getBoundingClientRect().width).toBeLessThanOrEqual(1);
    await user.tab();
    expect(skip).toHaveFocus();
    expect(skip.getBoundingClientRect().width).toBeGreaterThan(20);
    await user.keyboard('{Enter}');
    expect(screen.getByRole('main')).toHaveFocus();
  });

  it('@SHL-FR-01 the module rail is 52 px wide and fills the viewport height on the left', async () => {
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const rail = screen.getByRole('banner').getBoundingClientRect();
    expect(rail.width).toBe(52);
    expect(rail.left).toBe(0);
    expect(rail.top).toBe(0);
    expect(rail.height).toBe(window.innerHeight);
    // The view sits to the right of the rail, on the inset panel.
    expect(screen.getByRole('main').getBoundingClientRect().left).toBeGreaterThanOrEqual(52);
  });
});
