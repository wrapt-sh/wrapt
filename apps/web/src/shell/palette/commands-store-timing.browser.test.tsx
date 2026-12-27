import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useEffect, useLayoutEffect, useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { useCommand } from './commands-store';
import { usePaletteStore } from './store';

type ActFlag = { IS_REACT_ACT_ENVIRONMENT?: boolean };

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
  // The real scheduler: the window between a commit and its passive effects must exist.
  (globalThis as ActFlag).IS_REACT_ACT_ENVIRONMENT = false;
});
afterEach(() => {
  (globalThis as ActFlag).IS_REACT_ACT_ENVIRONMENT = true;
});

async function openPalette(Page: () => null | React.JSX.Element) {
  const user = userEvent.setup();
  await renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });
  await user.keyboard('{Control>}k{/Control}');
  const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
  await waitFor(() => {
    expect(box).toHaveFocus();
  });
  return { user, box };
}

/**
 * Runs `update` from a timer (the default lane, like a fetch result) and presses Enter in the
 * palette from a MutationObserver: after React committed the DOM, before its passive effects.
 */
async function enterRightAfterCommit(box: HTMLElement, marker: HTMLElement, update: () => void) {
  await new Promise<void>((resolve) => {
    const observer = new MutationObserver(() => {
      observer.disconnect();
      box.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      resolve();
    });
    observer.observe(marker, { characterData: true, subtree: true, childList: true });
    setTimeout(update, 0);
  });
  await new Promise((resolve) => setTimeout(resolve, 100));
}

describe('useCommand publishes at commit, not in passive effects', () => {
  for (const variant of ['root', 'sub-page'] as const) {
    it(`${variant}: Enter right after a host commit runs the closure of the committed render`, async () => {
      const calls: number[] = [];
      let setN: (n: number) => void = () => undefined;
      function Page() {
        const [n, set] = useState(0);
        useEffect(() => {
          setN = set;
        }, []);
        const run = () => {
          calls.push(n);
        };
        useCommand(
          variant === 'root'
            ? { id: 'probe.act', title: 'Probe action', run }
            : {
                id: 'probe.parent',
                title: 'Probe parent…',
                children: () => [{ id: 'probe.child', title: 'Probe child', run }],
              },
        );
        return <span data-testid="n">{n}</span>;
      }
      const { user, box } = await openPalette(Page);
      if (variant === 'root') {
        await user.type(box, '>probe action');
        await screen.findByRole('option', { name: /Probe action/ });
      } else {
        await user.type(box, '>probe parent');
        await screen.findByRole('option', { name: /Probe parent/ });
        await user.keyboard('{Enter}');
        await screen.findByRole('option', { name: /Probe child/ });
      }
      await enterRightAfterCommit(box, screen.getByTestId('n'), () => {
        setN(1);
      });
      expect(calls).toEqual([1]);
    });
  }

  it('a child whose host committed when=false does not run', async () => {
    const run = vi.fn();
    let setOn: (v: boolean) => void = () => undefined;
    function Page() {
      const [on, set] = useState(true);
      useEffect(() => {
        setOn = set;
      }, []);
      useCommand({
        id: 'probe.parent',
        title: 'Probe parent…',
        children: () => [{ id: 'probe.child', title: 'Probe child', when: () => on, run }],
      });
      return <span data-testid="m">{String(on)}</span>;
    }
    const { user, box } = await openPalette(Page);
    await user.type(box, '>probe parent');
    await screen.findByRole('option', { name: /Probe parent/ });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe child/ });
    await enterRightAfterCommit(box, screen.getByTestId('m'), () => {
      setOn(false);
    });
    expect(run).not.toHaveBeenCalled();
  });

  it('a command of a host whose unmount was committed does not run', async () => {
    const run = vi.fn();
    let setShow: (v: boolean) => void = () => undefined;
    function Host() {
      useCommand({ id: 'probe.act', title: 'Probe action', run });
      return null;
    }
    function Page() {
      const [show, set] = useState(true);
      useLayoutEffect(() => {
        setShow = set;
      }, []);
      return (
        <span data-testid="m">
          {show ? <Host /> : null}
          {String(show)}
        </span>
      );
    }
    const { user, box } = await openPalette(Page);
    await user.type(box, '>probe action');
    await screen.findByRole('option', { name: /Probe action/ });
    await enterRightAfterCommit(box, screen.getByTestId('m'), () => {
      setShow(false);
    });
    expect(run).not.toHaveBeenCalled();
  });
});
