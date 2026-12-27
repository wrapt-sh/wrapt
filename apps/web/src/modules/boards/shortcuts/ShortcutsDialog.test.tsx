import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore } from '../canvas/test-support';
import { installFakeShortcutSdk } from './fake-registry';
import { ShortcutsDialog } from './ShortcutsDialog';
import { BoardKeys } from './test-surface';

/** Axe over `container`: critical and serious violations only (jsdom has no layout for contrast). */
async function runAxe(container: Element) {
  const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
  return results.violations
    .filter((v) => v.impact === 'critical' || v.impact === 'serious')
    .map((v) => ({ id: v.id, help: v.help, nodes: v.nodes.map((n) => n.html) }));
}

const world = vi.hoisted<{ bindings: Record<string, string>; failNext: boolean; failGet: boolean }>(
  () => ({
    bindings: {},
    failNext: false,
    failGet: false,
  }),
);
const replaceShortcuts = vi.hoisted(() => vi.fn());
const notify = vi.hoisted(() => vi.fn());

// The registry hooks are the module's fake (the real registry is covered by the shell's tests).
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  ...(await import('./fake-registry')).fakeShortcutSdk,
  guardedMutationFn: <V, R>(fn: (variables: V) => Promise<R>) => fn,
  notify: (toast: unknown) => {
    notify(toast);
  },
}));
vi.mock('./api', () => ({
  shortcutsQuery: () => ({
    queryKey: ['boards', 'aux', 'shortcuts', 'me'],
    queryFn: () =>
      world.failGet
        ? Promise.reject(new Error('offline'))
        : Promise.resolve({ bindings: { ...world.bindings } }),
  }),
  replaceShortcuts: (bindings: Record<string, string>) => {
    replaceShortcuts(bindings);
    if (world.failNext) {
      world.failNext = false;
      return Promise.reject(new Error('boom'));
    }
    world.bindings = { ...bindings };
    return Promise.resolve({ bindings: { ...bindings } });
  },
}));

let uninstall: () => void = () => undefined;
beforeEach(() => {
  uninstall = installFakeShortcutSdk();
  world.bindings = {};
  world.failNext = false;
  world.failGet = false;
  replaceShortcuts.mockClear();
  notify.mockClear();
});
afterEach(() => {
  uninstall();
});

function render_(board?: ReturnType<typeof fakeUi>) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const onClose = vi.fn();
  const view = render(
    <>
      {board !== undefined && <BoardKeys ui={board} />}
      <QueryClientProvider client={client}>
        <ShortcutsDialog onClose={onClose} />
      </QueryClientProvider>
    </>,
  );
  return { ...view, onClose };
}

/** Opens the dialog and waits for the saved map (editing is off until it is loaded). */
async function open(board?: ReturnType<typeof fakeUi>) {
  const view = render_(board);
  await waitFor(() => {
    expect(screen.getByRole('button', { name: 'Change shortcut for Select tool' })).toBeEnabled();
  });
  return view;
}

const row = (label: string): HTMLElement => {
  const item = screen.getByText(label, { selector: 'span' }).closest('li');
  if (item === null) throw new Error(label);
  return item;
};
const change = (label: string) =>
  screen.getByRole('button', { name: `Change shortcut for ${label}` });
const resetRow = (label: string) =>
  screen.getByRole('button', { name: `Reset ${label} to default` });
const keyDown = (init: KeyboardEventInit): void => {
  fireEvent.keyDown(document.body, init);
};

describe('the shortcuts dialog', () => {
  it('lists the board bindings with their chords, and each alias only once', async () => {
    await open();
    expect(screen.getByRole('heading', { name: 'Keyboard shortcuts' })).toBeInTheDocument();
    expect(within(row('Select tool')).getByText('V')).toBeInTheDocument();
    expect(within(row('Undo')).getByText('Ctrl')).toBeInTheDocument();
    expect(screen.getAllByText('Zoom in', { selector: 'li > span' })).toHaveLength(1);
    expect(screen.getAllByText('Delete', { selector: 'li > span' })).toHaveLength(1);
  });

  it('starts with every Reset off, until something is changed', async () => {
    await open();
    expect(resetRow('Select tool')).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Reset all' })).toBeDisabled();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Done' })).toBeEnabled();
    });
  });

  it('records the pressed keys and saves the whole map', async () => {
    await open();
    await userEvent.click(change('Select tool'));
    expect(screen.getByRole('status')).toHaveTextContent('Press a new shortcut');
    keyDown({ key: 'y', code: 'KeyY' });
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ select: 'y' });
    });
    await waitFor(() => {
      expect(within(row('Select tool')).getByText('Y')).toBeInTheDocument();
    });
    expect(screen.queryByRole('status')).toBeNull();
    expect(resetRow('Select tool')).toBeEnabled();
  });

  it('keeps the saved overrides when it saves another one', async () => {
    world.bindings = { select: 'y' };
    await open();
    await waitFor(() => {
      expect(within(row('Select tool')).getByText('Y')).toBeInTheDocument();
    });
    await userEvent.click(change('Hand tool'));
    keyDown({ key: 'j', code: 'KeyJ' });
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ select: 'y', hand: 'j' });
    });
  });

  it('records modifiers as mod and a shifted letter with shift', async () => {
    await open();
    await userEvent.click(change('Duplicate'));
    keyDown({ key: 'U', code: 'KeyU', ctrlKey: true, shiftKey: true });
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ duplicate: 'mod+shift+u' });
    });
  });

  it('refuses a chord another binding uses, and says which', async () => {
    await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'h', code: 'KeyH' });
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'H is already used by Hand tool. Pick another shortcut.',
    );
    expect(replaceShortcuts).not.toHaveBeenCalled();
    // Still recording: the next key can be a good one.
    expect(screen.getByRole('status')).toBeInTheDocument();
    keyDown({ key: 'y', code: 'KeyY' });
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ select: 'y' });
    });
    await waitFor(() => {
      expect(screen.queryByRole('alert')).toBeNull();
    });
  });

  it('refuses reserved browser chords', async () => {
    await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 't', code: 'KeyT', ctrlKey: true });
    expect(await screen.findByRole('alert')).toHaveTextContent(/reserved by the browser/);
    expect(replaceShortcuts).not.toHaveBeenCalled();
  });

  it('refuses the shell chords', async () => {
    await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'k', code: 'KeyK', ctrlKey: true });
    expect(await screen.findByRole('alert')).toHaveTextContent(/used by the app itself/);
    expect(replaceShortcuts).not.toHaveBeenCalled();
  });

  it('reads Ctrl and mod as one key: Ctrl+Z is Undo', async () => {
    await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'z', code: 'KeyZ', ctrlKey: true });
    expect(await screen.findByRole('alert')).toHaveTextContent(/already used by Undo/);
  });

  it('cancels with Escape or the Cancel button, without closing the dialog or saving', async () => {
    const { onClose } = await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'Escape', code: 'Escape' });
    expect(screen.queryByRole('status')).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
    await userEvent.click(change('Select tool'));
    await userEvent.click(screen.getByRole('button', { name: 'Change shortcut for Select tool' }));
    expect(screen.queryByRole('status')).toBeNull();
    expect(replaceShortcuts).not.toHaveBeenCalled();
  });

  it('does not take Tab, so the keyboard is never trapped', async () => {
    await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'Tab', code: 'Tab' });
    expect(screen.queryByRole('status')).toBeNull();
    expect(replaceShortcuts).not.toHaveBeenCalled();
  });

  it('resets one row and keeps the others', async () => {
    world.bindings = { select: 'y', hand: 'j' };
    await open();
    await waitFor(() => {
      expect(resetRow('Select tool')).toBeEnabled();
    });
    await userEvent.click(resetRow('Select tool'));
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ hand: 'j' });
    });
    await waitFor(() => {
      expect(within(row('Select tool')).getByText('V')).toBeInTheDocument();
    });
    expect(within(row('Hand tool')).getByText('J')).toBeInTheDocument();
  });

  it('resets all with an empty map', async () => {
    world.bindings = { select: 'y', hand: 'j' };
    await open();
    const all = screen.getByRole('button', { name: 'Reset all' });
    await waitFor(() => {
      expect(all).toBeEnabled();
    });
    await userEvent.click(all);
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({});
    });
    await waitFor(() => {
      expect(all).toBeDisabled();
    });
  });

  it('shows the default for a saved override that cannot be used, and drops it on the next save', async () => {
    world.bindings = { select: 'h', hand: 'mod+t', nope: 'q' };
    await open();
    await userEvent.click(change('Text tool'));
    keyDown({ key: 'j', code: 'KeyJ' });
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ text: 'j' });
    });
    expect(within(row('Select tool')).getByText('V')).toBeInTheDocument();
  });

  it('tells the person when the save fails and keeps the old chord', async () => {
    world.failNext = true;
    await open();
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'y', code: 'KeyY' });
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith(
        expect.objectContaining({ title: 'Could not save the shortcut' }),
      );
    });
    expect(within(row('Select tool')).getByText('V')).toBeInTheDocument();
  });

  it('does not offer editing while the saved map cannot be read, and saves nothing built from defaults', async () => {
    world.bindings = { hand: 'j' };
    world.failGet = true;
    render_();
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not load your shortcuts/);
    expect(change('Select tool')).toBeDisabled();
    expect(resetRow('Hand tool')).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Reset all' })).toBeDisabled();
    expect(replaceShortcuts).not.toHaveBeenCalled();
    // Retry once the read works again: editing opens, and the saved shortcut is kept in the save.
    world.failGet = false;
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    await waitFor(() => {
      expect(change('Select tool')).toBeEnabled();
    });
    await userEvent.click(change('Select tool'));
    keyDown({ key: 'y', code: 'KeyY' });
    await waitFor(() => {
      expect(replaceShortcuts).toHaveBeenCalledWith({ hand: 'j', select: 'y' });
    });
  });

  it('keeps the board keys off while it is open: Backspace does not delete, Esc closes', async () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0 }]);
    store.select([itemId(1)]);
    const { onClose } = await open(fakeUi(store));
    const done = screen.getByRole('button', { name: 'Done' });
    done.focus();
    fireEvent.keyDown(done, { key: 'Backspace', code: 'Backspace' });
    fireEvent.keyDown(done, { key: 'Delete', code: 'Delete' });
    expect(store.sortedItems()).toHaveLength(1);
    fireEvent.keyDown(done, { key: 'Escape', code: 'Escape' });
    // One Escape closes once: the dialog and the overlay binding must not both call onClose.
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(store.selection).toEqual([itemId(1)]);
  });

  it('closes with Done', async () => {
    const { onClose } = await open();
    await userEvent.click(screen.getByRole('button', { name: 'Done' }));
    expect(onClose).toHaveBeenCalled();
  });

  it('has no accessibility violations, listing and recording', async () => {
    world.bindings = { select: 'y' };
    const view = await open();
    await waitFor(() => {
      expect(within(row('Select tool')).getByText('Y')).toBeInTheDocument();
    });
    expect(await runAxe(view.baseElement)).toEqual([]);
    await userEvent.click(change('Hand tool'));
    keyDown({ key: 'y', code: 'KeyY' });
    await screen.findByRole('alert');
    expect(await runAxe(view.baseElement)).toEqual([]);
  });
});
