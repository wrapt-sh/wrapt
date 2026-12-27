import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { mockPhone } from '@/test/phone';
import { renderApp } from '@/test/render-app';
import switcherSource from '../projects/ProjectSwitcher.tsx?raw';

let restore: (() => void) | undefined;
afterEach(() => {
  restore?.();
  restore = undefined;
});

const openAccountMenu = async () => {
  await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
  await userEvent.click(screen.getByRole('button', { name: /^Account menu/ }));
  return screen.findByRole('menu');
};

describe('popup sides follow the layout @SHL-FR-01', () => {
  it('opens the account menu below its trigger on a phone', async () => {
    restore = mockPhone();
    const menu = await openAccountMenu();
    expect(menu.closest('[data-side]')).toHaveAttribute('data-side', 'bottom');
  });

  it('keeps the account menu to the right of the rail on desktop', async () => {
    const menu = await openAccountMenu();
    expect(menu.closest('[data-side]')).toHaveAttribute('data-side', 'right');
  });

  it('gives the project switcher menu the same rule', () => {
    expect(switcherSource).toContain("side={phone ? 'bottom' : 'right'}");
    expect(switcherSource).toContain('usePhoneLayout()');
  });
});
