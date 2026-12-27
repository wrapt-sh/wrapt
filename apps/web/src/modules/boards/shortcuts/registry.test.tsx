import { fireEvent, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { BoardUi } from '../canvas/board-ui';
import { useBoardShortcuts } from '../canvas/shortcuts';
import { fakeUi } from '../canvas/test-support';
import { installFakeShortcutSdk } from './fake-registry';

// The registry hooks are the module's fake (the real registry is covered by the shell's tests).
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  ...(await import('./fake-registry')).fakeShortcutSdk,
}));

let uninstall: () => void = () => undefined;
beforeEach(() => {
  uninstall = installFakeShortcutSdk();
});
afterEach(() => {
  uninstall();
});

/** The board's shortcuts under a registry that, like the real one, rejects clashing chords. */
function Surface({
  ui,
  overrides,
}: {
  ui: BoardUi;
  overrides?: Readonly<Record<string, string>> | undefined;
}) {
  useBoardShortcuts(ui, overrides);
  return null;
}

function mount(ui: BoardUi, overrides?: Readonly<Record<string, string>>) {
  return render(<Surface ui={ui} overrides={overrides} />);
}

const press = (key: string): void => {
  fireEvent.keyDown(document.body, {
    key,
    code: /^[a-z]$/.test(key) ? `Key${key.toUpperCase()}` : '',
  });
};

describe('saved shortcuts through a registry', () => {
  it('uses the defaults while nothing is loaded', () => {
    const ui = fakeUi();
    mount(ui, undefined);
    press('n');
    expect(ui.state.get().tool).toBe('sticky');
  });

  it('runs a rebound binding on its new chord and not on the old one', () => {
    const ui = fakeUi();
    mount(ui, { sticky: 'y' });
    press('y');
    expect(ui.state.get().tool).toBe('sticky');
    ui.setTool('select');
    press('n');
    expect(ui.state.get().tool).toBe('select');
  });

  it('follows a new map without a reload (the dialog saved it)', () => {
    const ui = fakeUi();
    const view = mount(ui, { sticky: 'y' });
    view.rerender(<Surface ui={ui} overrides={{ sticky: 'j' }} />);
    press('j');
    expect(ui.state.get().tool).toBe('sticky');
  });

  it('opens the board when the saved overrides conflict, are reserved or are garbage', () => {
    const ui = fakeUi();
    expect(() => {
      mount(ui, {
        select: 'h', // another binding's default
        hand: 'h', // two overrides on one chord
        text: 'mod+t', // reserved
        shape: 'g', // the shell's `g` sequences
        card: 'mod+k', // the command palette
        pen: 'Not a chord',
        nope: 'q',
        undo: 'mod+d', // Duplicate's default
      });
    }).not.toThrow();
    // The defaults of the dropped overrides still work.
    press('h');
    expect(ui.state.get().tool).toBe('hand');
    press('v');
    expect(ui.state.get().tool).toBe('select');
    press('s');
    expect(ui.state.get().tool).toBe('shape');
    press('t');
    expect(ui.state.get().tool).toBe('text');
  });
});
