import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command, CommandContext } from '../sdk';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { isColdOpenActive } from './cold-open';
import { resetPaletteLoader } from './preload';
import { usePaletteStore } from './store';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

describe('a palette that fails on its first render after a cold open', () => {
  it('stops capturing keys once the failure notice shows', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    let fail = true;
    const modules = createFixtureModules().map((m) =>
      m.id === 'tasks'
        ? {
            ...m,
            commands: (ctx: CommandContext): readonly Command[] => {
              if (fail) throw new Error('commands factory failed');
              return m.commands?.(ctx) ?? [];
            },
          }
        : m,
    );
    resetPaletteLoader(); // the next open is cold
    const user = userEvent.setup();
    await renderLinks(() => <input aria-label="Quick note" />, {
      services: createFixtureServices({ role: 'admin', modules }),
    });
    const field = screen.getByRole('textbox', { name: 'Quick note' });
    await user.click(field);
    await user.keyboard('{Control>}k{/Control}');
    await screen.findByText('Could not load this part.');
    expect(isColdOpenActive()).toBe(false);
    fail = false;
    await user.click(field);
    await user.keyboard('hello');
    errors.mockRestore();
    expect((field as HTMLInputElement).value).toBe('hello');
  });
});
