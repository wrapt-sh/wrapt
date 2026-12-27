import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useEffect, useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command } from '../sdk';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { useCommand } from './commands-store';
import { matchCommands } from './providers/commands';
import { usePaletteStore } from './store';

vi.mock('./providers/commands', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./providers/commands')>();
  return { ...actual, matchCommands: vi.fn(actual.matchCommands) };
});

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

const chord = '{Control>}k{/Control}';
const input = () => screen.findByRole('combobox', { name: 'Search or run a command' });

async function openWith(Page: () => null | React.JSX.Element) {
  const user = userEvent.setup();
  await renderLinks(Page, { services: createFixtureServices({ role: 'admin' }) });
  await user.keyboard(chord);
  const box = await input();
  await waitFor(() => {
    expect(box).toHaveFocus();
  });
  return { user, box };
}

describe('contextual commands while the palette is open', () => {
  it('@SHL-FR-15 activating a command runs its latest run, not the one it had when the row was built', async () => {
    const calls: number[] = [];
    let bump: () => void = () => undefined;
    function Page() {
      const [n, setN] = useState(0);
      useEffect(() => {
        bump = () => {
          setN((x) => x + 1);
        };
      }, []);
      useCommand({
        id: 'probe.act',
        title: 'Probe action',
        run: () => {
          calls.push(n);
        },
      });
      return null;
    }
    const { user, box } = await openWith(Page);
    await user.type(box, '>probe');
    await waitFor(() => {
      expect(screen.getByRole('option', { name: /Probe action/ })).toBeVisible();
    });
    act(() => {
      bump();
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(calls).toEqual([1]);
    });
  });

  it('@SHL-FR-15 a command whose when became false is not run', async () => {
    const run = vi.fn();
    let hide: () => void = () => undefined;
    function Page() {
      const [on, setOn] = useState(true);
      useEffect(() => {
        hide = () => {
          setOn(false);
        };
      }, []);
      useCommand({ id: 'probe.when', title: 'Probe gated', when: () => on, run });
      return null;
    }
    const { user, box } = await openWith(Page);
    await user.type(box, '>probe');
    await waitFor(() => {
      expect(screen.getByRole('option', { name: /Probe gated/ })).toBeVisible();
    });
    act(() => {
      hide();
    });
    await user.keyboard('{Enter}');
    expect(run).not.toHaveBeenCalled();
  });
});

describe('sub-page commands while the palette is open', () => {
  function subPage(opts: { calls: number[]; gated?: boolean }) {
    let bump: () => void = () => undefined;
    function Page() {
      const [n, setN] = useState(0);
      useEffect(() => {
        bump = () => {
          setN((x) => x + 1);
        };
      }, []);
      useCommand({
        id: 'probe.parent',
        title: 'Probe parent…',
        children: () => [
          {
            id: 'probe.child',
            title: 'Probe child',
            when: () => !opts.gated || n === 0,
            run: () => {
              opts.calls.push(n);
            },
          },
        ],
      });
      return null;
    }
    return {
      Page,
      bump: () => {
        bump();
      },
    };
  }

  async function openChild(Page: () => null | React.JSX.Element) {
    const { user, box } = await openWith(Page);
    await user.type(box, '>probe parent');
    await waitFor(() => {
      expect(screen.getByRole('option', { name: /Probe parent/ })).toBeVisible();
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(screen.getByRole('option', { name: /Probe child/ })).toBeVisible();
    });
    return user;
  }

  it('@SHL-FR-15 a child runs the latest closure after its parent re-rendered', async () => {
    const calls: number[] = [];
    const { Page, bump } = subPage({ calls });
    const user = await openChild(Page);
    act(() => {
      bump();
    });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(calls).toEqual([1]);
    });
  });

  it('@SHL-FR-15 a child whose when became false is not run', async () => {
    const calls: number[] = [];
    const { Page, bump } = subPage({ calls, gated: true });
    const user = await openChild(Page);
    act(() => {
      bump();
    });
    await user.keyboard('{Enter}');
    expect(calls).toEqual([]);
  });
});

describe('a pending command', () => {
  function pending() {
    let finish: () => void = () => undefined;
    const run = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    function Page() {
      useCommand({ id: 'probe.slow', title: 'Probe slow', run });
      return null;
    }
    return {
      run,
      Page,
      finish: () => {
        finish();
      },
    };
  }

  it('@SHL-FR-15 runs once for repeated Enter', async () => {
    const { run, Page, finish } = pending();
    const { user, box } = await openWith(Page);
    await user.type(box, '>probe slow');
    await waitFor(() => {
      expect(screen.getByRole('option', { name: /Probe slow/ })).toBeVisible();
    });
    await user.keyboard('{Enter}{Enter}{Enter}');
    expect(run).toHaveBeenCalledTimes(1);
    finish();
  });

  it('@SHL-FR-15 runs once for repeated pointer activation', async () => {
    const { run, Page, finish } = pending();
    const { user, box } = await openWith(Page);
    await user.type(box, '>probe slow');
    const option = await within(screen.getByRole('listbox', { name: 'Results' })).findByRole(
      'option',
      { name: /Probe slow/ },
    );
    await user.click(option);
    await user.click(option);
    expect(run).toHaveBeenCalledTimes(1);
    finish();
  });
});

/** A host whose state a test can change from outside; `render` receives the state. */
function controlled<T>(initial: T, render: (value: T) => Command | readonly Command[]) {
  let set: (value: T) => void = () => undefined;
  function Page() {
    const [value, setValue] = useState(initial);
    useEffect(() => {
      set = setValue;
    }, []);
    useCommand(render(value));
    return null;
  }
  return {
    Page,
    set: (value: T) => {
      act(() => {
        set(value);
      });
    },
  };
}

async function openParent(Page: () => null | React.JSX.Element, title = 'Probe parent') {
  const { user, box } = await openWith(Page);
  await user.type(box, `>${title.toLowerCase()}`);
  await waitFor(() => {
    expect(screen.getByRole('option', { name: new RegExp(title) })).toBeVisible();
  });
  await user.keyboard('{Enter}');
  return { user, box };
}

describe('async sub-pages', () => {
  it('@SHL-FR-15 runs the loaded child and never calls children speculatively', async () => {
    const run = vi.fn();
    const children = vi.fn(() =>
      Promise.resolve<readonly Command[]>([{ id: 'probe.child', title: 'Probe child', run }]),
    );
    const host = controlled(0, (n) => ({
      id: 'probe.parent',
      title: `Probe parent…`,
      children,
      keywords: [String(n)],
    }));
    const { user } = await openParent(host.Page);
    await screen.findByRole('option', { name: /Probe child/ });
    expect(children).toHaveBeenCalledTimes(1);
    host.set(1);
    host.set(2);
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(run).toHaveBeenCalledTimes(1);
    });
    expect(children).toHaveBeenCalledTimes(1);
  });

  it('@SHL-FR-15 reloads an open async page once per registrations change', async () => {
    const children = vi.fn(() =>
      Promise.resolve<readonly Command[]>([
        { id: 'probe.child', title: 'Probe child', run: vi.fn() },
      ]),
    );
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
      useCommand({ id: 'probe.parent', title: 'Probe parent…', children });
      return on ? <Other /> : null;
    }
    await openParent(Page);
    await screen.findByRole('option', { name: /Probe child/ });
    expect(children).toHaveBeenCalledTimes(1);
    act(() => {
      mountOther(true);
    });
    await waitFor(() => {
      expect(children).toHaveBeenCalledTimes(2);
    });
    await screen.findByRole('option', { name: /Probe child/ });
    expect(children).toHaveBeenCalledTimes(2);
  });

  it('@SHL-FR-15 a rejecting loader shows an error state with Retry and no unhandled rejection', async () => {
    const rejections: unknown[] = [];
    const onRejection = (event: PromiseRejectionEvent) => {
      rejections.push(event.reason);
      event.preventDefault();
    };
    window.addEventListener('unhandledrejection', onRejection);
    let fail = true;
    const children = vi.fn(() =>
      fail
        ? Promise.reject(new Error('boom'))
        : Promise.resolve<readonly Command[]>([
            { id: 'probe.child', title: 'Probe child', run: vi.fn() },
          ]),
    );
    const { Page } = controlled(0, () => ({
      id: 'probe.parent',
      title: 'Probe parent…',
      children,
    }));
    const { user } = await openParent(Page);
    const retry = await screen.findByRole('option', { name: /Retry/ });
    expect(screen.getByRole('listbox', { name: 'Results' })).toHaveTextContent(/Could not load/);
    fail = false;
    await user.click(retry);
    await screen.findByRole('option', { name: /Probe child/ });
    await new Promise((resolve) => setTimeout(resolve, 50));
    window.removeEventListener('unhandledrejection', onRejection);
    expect(rejections).toEqual([]);
  });
});

describe('Retry is bound to its page and reads it once', () => {
  it('activating the Retry row of a synchronously failed page reloads it with one loader call', async () => {
    let fail = true;
    const children = vi.fn((): readonly Command[] => {
      if (fail) throw new Error('boom');
      return [{ id: 'probe.child', title: 'Probe child', run: vi.fn() }];
    });
    const { Page } = controlled(0, () => ({
      id: 'probe.parent',
      title: 'Probe parent…',
      children,
    }));
    const { user } = await openParent(Page);
    const retry = await screen.findByRole('option', { name: /Retry/ });
    expect(children).toHaveBeenCalledTimes(1);
    fail = false;
    await user.click(retry);
    await screen.findByRole('option', { name: /Probe child/ });
    expect(children).toHaveBeenCalledTimes(2);
  });
});

describe('nested sub-pages', () => {
  it('@SHL-FR-15 a depth-2 child runs its latest closure after the root host re-rendered', async () => {
    const calls: number[] = [];
    const host = controlled(0, (n) => ({
      id: 'probe.parent',
      title: 'Probe parent…',
      children: () => [
        {
          id: 'probe.mid',
          title: 'Probe middle…',
          children: () => [
            {
              id: 'probe.leaf',
              title: 'Probe leaf',
              run: () => {
                calls.push(n);
              },
            },
          ],
        },
      ],
    }));
    const { user } = await openParent(host.Page);
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe leaf/ });
    host.set(7);
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(calls).toEqual([7]);
    });
  });
});

describe('an asynchronous ancestor beneath a synchronous sub-page', () => {
  it('@SHL-FR-15 reloads when the registrations change, and the old descendant closure is not run meanwhile', async () => {
    const calls: number[] = [];
    let loads = 0;
    let finish: (list: readonly Command[]) => void = () => undefined;
    const middle = (version: number): Command => ({
      id: 'probe.mid',
      title: 'Probe middle…',
      children: () => [
        {
          id: 'probe.leaf',
          title: 'Probe leaf',
          run: () => {
            calls.push(version);
          },
        },
      ],
    });
    const asyncParent: Command = {
      id: 'probe.async',
      title: 'Probe async…',
      children: () => {
        loads += 1;
        const version = loads;
        return version === 1
          ? Promise.resolve([middle(version)])
          : new Promise<readonly Command[]>((resolve) => {
              finish = () => {
                resolve([middle(version)]);
              };
            });
      },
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
      useCommand({ id: 'probe.parent', title: 'Probe parent…', children: () => [asyncParent] });
      return on ? <Other /> : null;
    }
    const { user } = await openParent(Page);
    await screen.findByRole('option', { name: /Probe async/ });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe middle/ });
    await user.keyboard('{Enter}');
    await screen.findByRole('option', { name: /Probe leaf/ });

    act(() => {
      mountOther(true);
    });
    await waitFor(() => {
      expect(loads).toBe(2);
    });
    await user.keyboard('{Enter}'); // the ancestor is reloading: nothing runs
    expect(calls).toEqual([]);

    act(() => {
      finish([]);
    });
    await screen.findByRole('option', { name: /Probe leaf/ });
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(calls).toEqual([2]);
    });
  });
});

describe('stale rows', () => {
  it('@SHL-FR-15 a removed sub-page child is not run and the alert says so', async () => {
    const run = vi.fn();
    let present = true;
    const { Page } = controlled(0, () => ({
      id: 'probe.parent',
      title: 'Probe parent…',
      children: () => (present ? [{ id: 'probe.child', title: 'Probe child', run }] : []),
    }));
    const { user } = await openParent(Page);
    await screen.findByRole('option', { name: /Probe child/ });
    present = false; // changes without a render of the host: the row is stale
    await user.keyboard('{Enter}');
    expect(run).not.toHaveBeenCalled();
    expect(await screen.findByRole('alert')).toHaveTextContent('No longer available');
    expect(screen.getByRole('combobox', { name: 'Search or run a command' })).toBeVisible();
  });

  it('@SHL-FR-15 a command whose when turns false while the palette is open is announced, not run', async () => {
    const run = vi.fn();
    let on = true;
    const { Page } = controlled(0, () => ({
      id: 'probe.gated',
      title: 'Probe gated',
      when: () => on,
      run,
    }));
    const { user, box } = await openWith(Page);
    await user.type(box, '>probe gated');
    await screen.findByRole('option', { name: /Probe gated/ });
    on = false;
    await user.keyboard('{Enter}');
    expect(run).not.toHaveBeenCalled();
    expect(await screen.findByRole('alert')).toHaveTextContent('No longer available');
  });
});

describe('rows follow the live commands', () => {
  it('@SHL-FR-15 a command whose when flips to true appears and one that flips to false goes', async () => {
    const host = controlled(false, (on) => [
      { id: 'probe.late', title: 'Probe late', when: () => on, run: () => undefined },
      { id: 'probe.early', title: 'Probe early', when: () => !on, run: () => undefined },
    ]);
    const { user, box } = await openWith(host.Page);
    await user.type(box, '>probe');
    await screen.findByRole('option', { name: /Probe early/ });
    expect(screen.queryByRole('option', { name: /Probe late/ })).toBeNull();
    host.set(true);
    await screen.findByRole('option', { name: /Probe late/ });
    await waitFor(() => {
      expect(screen.queryByRole('option', { name: /Probe early/ })).toBeNull();
    });
  });

  it('@SHL-FR-15 a renamed and an added synchronous child show on the open page', async () => {
    const host = controlled(0, (n) => ({
      id: 'probe.parent',
      title: 'Probe parent…',
      children: () => [
        { id: 'probe.a', title: n === 0 ? 'Alpha' : 'Alpha renamed', run: () => undefined },
        ...(n > 0 ? [{ id: 'probe.b', title: 'Beta added', run: () => undefined }] : []),
      ],
    }));
    await openParent(host.Page);
    await screen.findByRole('option', { name: /Alpha/ });
    host.set(1);
    await screen.findByRole('option', { name: /Alpha renamed/ });
    await screen.findByRole('option', { name: /Beta added/ });
  });

  it('@SHL-FR-15 a run-only change does not rebuild the list', async () => {
    const calls: number[] = [];
    const host = controlled(0, (n) => ({
      id: 'probe.act',
      title: 'Probe action',
      run: () => {
        calls.push(n);
      },
    }));
    const { user, box } = await openWith(host.Page);
    await user.type(box, '>probe');
    await screen.findByRole('option', { name: /Probe action/ });
    const before = vi.mocked(matchCommands).mock.calls.length;
    host.set(1);
    host.set(2);
    host.set(3);
    expect(vi.mocked(matchCommands).mock.calls.length).toBe(before);
  });
});
