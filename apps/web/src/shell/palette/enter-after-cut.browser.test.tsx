import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useEffect, useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import type { Command } from '../sdk';
import { useCommand } from './commands-store';
import { usePaletteStore } from './store';

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});
afterEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

describe('Enter right after an asynchronous cut is committed', () => {
  it('B18 runs the row of the page the user sees, on the first Enter', async () => {
    const runA1 = vi.fn();
    const reload = deferred<readonly Command[]>();
    let aCalls = 0;
    const bParent: Command = {
      id: 'probe.b',
      title: 'Probe b…',
      children: () =>
        Promise.resolve([{ id: 'probe.bx', title: 'Probe bx', run: () => undefined }]),
    };
    const a1: Command = { id: 'probe.a1', title: 'Probe a1', run: runA1 };
    const aChildren = () => {
      aCalls += 1;
      return aCalls === 1 ? Promise.resolve([bParent, a1]) : reload.promise;
    };
    let mountOther: (on: boolean) => void = () => undefined;
    function Other() {
      useCommand({ id: 'probe.other', title: 'Probe other', run: () => undefined });
      return null;
    }
    function Page() {
      const [on, setOn] = useState(false);
      useEffect(() => {
        mountOther = setOn;
      }, []);
      useCommand({ id: 'probe.a', title: 'Probe aaa…', children: aChildren });
      return on ? <Other /> : null;
    }
    const user = userEvent.setup();
    await renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });
    await user.keyboard('{Control>}k{/Control}');
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
    await user.type(box, '>probe aaa');
    await screen.findByRole('option', { name: /Probe aaa/ });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe b/ });
    await user.keyboard('{Enter}'); // "Probe b…" is the first row
    await screen.findByRole('option', { name: /Probe bx/ });
    act(() => {
      mountOther(true); // a registration change: A reloads, B is stale
    });
    await waitFor(() => {
      expect(aCalls).toBe(2);
    });
    // Outside act, so the commit and the key press are separate tasks, as in a browser.
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = false;
    const nav = screen.getByRole('navigation', { name: 'Palette path' });
    await new Promise<void>((resolve) => {
      const observer = new MutationObserver(() => {
        observer.disconnect();
        // The commit shows page A (B was cut); effects have not run yet.
        box.dispatchEvent(
          new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
        );
        resolve();
      });
      observer.observe(nav, { childList: true, subtree: true });
      setTimeout(() => {
        reload.resolve([a1]); // B is gone from A's new list
      }, 0);
    });
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(runA1).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(/No longer available/)).toBeNull();
  }, 15_000);
});
