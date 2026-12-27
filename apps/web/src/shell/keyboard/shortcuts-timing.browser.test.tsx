import { screen } from '@testing-library/react';
import { useEffect, useLayoutEffect, useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { useShortcut, useShortcutScope } from './hooks';

type ActFlag = { IS_REACT_ACT_ENVIRONMENT?: boolean };

beforeEach(() => {
  localStorage.clear();
  // The real scheduler: the window between a commit and its passive effects must exist.
  (globalThis as ActFlag).IS_REACT_ACT_ENVIRONMENT = false;
});
afterEach(() => {
  (globalThis as ActFlag).IS_REACT_ACT_ENVIRONMENT = true;
});

const press = () => {
  document.body.dispatchEvent(
    new KeyboardEvent('keydown', {
      key: 'y',
      code: 'KeyY',
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    }),
  );
};

/**
 * Runs `update` from a timer (the default lane, like a fetch result) and presses the key from a
 * MutationObserver: after React committed the DOM, before its passive effects.
 */
async function pressRightAfterCommit(marker: HTMLElement, update: () => void) {
  await new Promise<void>((resolve) => {
    const observer = new MutationObserver(() => {
      observer.disconnect();
      press();
      resolve();
    });
    observer.observe(marker, { characterData: true, subtree: true, childList: true });
    setTimeout(update, 0);
  });
  await new Promise((resolve) => setTimeout(resolve, 100));
}

const mount = (Page: () => React.JSX.Element) =>
  renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });

const binding = { id: 'probe.y', keys: 'mod+y', group: 'Probe', label: 'Probe' } as const;

describe('shortcut hooks follow the commit, not the passive effects', () => {
  it('a key right after a host commit runs the closure of the committed render', async () => {
    const calls: number[] = [];
    let setN: (n: number) => void = () => undefined;
    function Page() {
      const [n, set] = useState(0);
      useEffect(() => {
        setN = set;
      }, []);
      useShortcut({
        ...binding,
        scope: 'global',
        run: () => {
          calls.push(n);
        },
      });
      return <span data-testid="m">{n}</span>;
    }
    await mount(Page);
    await pressRightAfterCommit(screen.getByTestId('m'), () => {
      setN(1);
    });
    expect(calls).toEqual([1]);
  });

  it('a binding whose host committed when=false does not run', async () => {
    const run = vi.fn();
    let setOn: (v: boolean) => void = () => undefined;
    function Page() {
      const [on, set] = useState(true);
      useEffect(() => {
        setOn = set;
      }, []);
      useShortcut({ ...binding, scope: 'global', when: () => on, run });
      return <span data-testid="m">{String(on)}</span>;
    }
    await mount(Page);
    await pressRightAfterCommit(screen.getByTestId('m'), () => {
      setOn(false);
    });
    expect(run).not.toHaveBeenCalled();
  });

  it('a binding of a host whose unmount was committed does not run', async () => {
    const run = vi.fn();
    let setShow: (v: boolean) => void = () => undefined;
    function Host() {
      useShortcut({ ...binding, scope: 'global', run });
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
    await mount(Page);
    await pressRightAfterCommit(screen.getByTestId('m'), () => {
      setShow(false);
    });
    expect(run).not.toHaveBeenCalled();
  });

  it('an overlay scope mounted by a commit blocks a lower-scope binding at once', async () => {
    const run = vi.fn();
    let setShow: (v: boolean) => void = () => undefined;
    function Overlay() {
      useShortcutScope('overlay:probe');
      return null;
    }
    function Page() {
      const [show, set] = useState(false);
      useLayoutEffect(() => {
        setShow = set;
      }, []);
      useShortcut({ ...binding, scope: 'global', run });
      return (
        <span data-testid="m">
          {show ? <Overlay /> : null}
          {String(show)}
        </span>
      );
    }
    await mount(Page);
    await pressRightAfterCommit(screen.getByTestId('m'), () => {
      setShow(true);
    });
    expect(run).not.toHaveBeenCalled();
  });
});
