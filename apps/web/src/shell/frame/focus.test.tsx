import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { renderApp } from '@/test/render-app';

// jsdom cannot compute Tailwind CSS, so the class names are what can be checked here: a utility
// `outline-none` on a focusable control would override the base `:focus-visible` outline.
describe('frame focus indicator', () => {
  it('does not remove the outline on the brand link, module links or the account button', async () => {
    await renderApp('/');
    const controls = [
      screen.getByRole('link', { name: 'Wrapt' }),
      ...screen
        .getAllByRole('navigation', { name: 'Modules' })
        .flatMap((nav) => [...nav.querySelectorAll('a')]),
      screen.getByRole('button', { name: /^Account menu/ }),
    ];
    expect(controls.length).toBeGreaterThan(2);
    for (const control of controls) {
      expect(control.className).not.toMatch(/(^|\s)outline-none(\s|$)/);
    }
  });
});
