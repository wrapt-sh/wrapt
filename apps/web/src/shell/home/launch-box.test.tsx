import { setModuleApi } from '@/data/module-api';
import { onlineManager } from '@tanstack/react-query';
import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { useEffect } from 'react';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { clearClientState } from '@/data/session';
import { handlers } from '@/mocks/handlers';
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockState } from '@/mocks/state';
import type { LaunchControlsProps, LaunchModeSpec, ModuleManifest } from '@/shell/sdk/manifest';
import { signInMock } from '@/shell/states/test-harness';
import { FakeRecognizer, installFakeRecognizer } from '@/test/fake-recognizer';
import { fixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

/*
 * Home's box (plan E1, E2, E3, E13; PRD-00 SHL-FR-141): the text, the pills from `[[` and
 * *+ Context*, dictation, the mode switch and Send. The modes here are fixtures; Threads' own mode
 * is in `modules/threads/launch/thread-launch.test.tsx`.
 */

const server = setupServer(...handlers);
let signed: ReturnType<typeof signInMock>;
let uninstall: () => void = () => undefined;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  resetMockState();
  resetMockInbox();
  signed = signInMock();
  setModuleApi(signed.api);
  sent.mockReset();
  seen.length = 0;
});
afterEach(() => {
  uninstall();
  uninstall = () => undefined;
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  setModuleApi(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
  vi.restoreAllMocks();
});

const sent = vi.fn<(box: { mode: string; text: string; pills: readonly string[] }) => void>();
/** Every set of props a fixture mode's controls rendered with, newest last. */
const seen: { mode: string; props: LaunchControlsProps }[] = [];

/** A fixture mode: its chips say which mode it is, and Send is ready with text or a pill. */
function recordingMode(id: string, overrides: Partial<LaunchModeSpec> = {}): LaunchModeSpec {
  function Controls(props: LaunchControlsProps) {
    seen.push({ mode: id, props });
    const { text, pills, setSubmit } = props;
    useEffect(() => {
      setSubmit({
        ready: text.trim() !== '' || pills.length > 0,
        pending: false,
        send: () => {
          sent({ mode: id, text, pills: pills.map((p) => p.ref) });
        },
      });
      return () => {
        setSubmit(null);
      };
    }, [text, pills, setSubmit]);
    return <p>Chips of {id}</p>;
  }
  return {
    id,
    label: `Mode ${id}`,
    priority: 2,
    inputLabel: `Describe ${id}`,
    placeholder: `Placeholder of ${id}`,
    useAvailability: () => ({ available: true }),
    Controls,
    ...overrides,
  };
}

function modulesWith(modes: readonly LaunchModeSpec[]): readonly ModuleManifest[] {
  return fixtureModules.map((m) => (m.id === 'threads' ? { ...m, launch: modes } : m));
}

async function openBox(
  modes: readonly LaunchModeSpec[] = [recordingMode('one')],
  role: 'member' | 'guest' | 'admin' = 'member',
) {
  const services = createFixtureServices({ api: signed.api, modules: modulesWith(modes), role });
  const view = await renderApp('/', { services });
  const box = await screen.findByRole('region', { name: /^Mode / });
  return { ...view, box, user: userEvent.setup() };
}
const lastPills = () => seen.at(-1)?.props.pills.map((p) => ({ ...p })) ?? [];

describe("Home's box: pills (plan E3)", () => {
  it('turns a [[ pick into a pill instead of text in the message', async () => {
    const { box, user } = await openBox();
    const input = within(box).getByRole('textbox', { name: 'Describe one' });
    // `[[` types one literal `[` in user-event.
    await user.type(input, 'Look at [[[[growth');
    const list = await screen.findByRole('listbox', { name: 'References' });
    await user.click(within(list).getByRole('option', { name: /M-41/ }));
    expect(input).toHaveValue('Look at ');
    const pill = within(box).getByText('M-41').closest('[data-pill]') as HTMLElement;
    expect(within(pill).getByText('Growth sync')).toBeVisible();
    expect(lastPills()).toEqual([{ ref: 'M-41', kind: 'meeting', title: 'Growth sync' }]);
    expect(screen.queryByRole('listbox', { name: 'References' })).toBeNull();
  });

  it('adds a pill from + Context and takes it away with its ×', async () => {
    const { box, user } = await openBox();
    await user.click(within(box).getByRole('button', { name: 'Context' }));
    const dialog = await screen.findByRole('dialog', { name: 'Add context' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Search for context' }), 'quality');
    await user.click(await within(dialog).findByRole('button', { name: /T-205/ }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Add context' })).toBeNull();
    });
    expect(lastPills()).toEqual([
      {
        ref: 'T-205',
        kind: 'task',
        title: 'Quality Check: list failing tests in the PR comment',
      },
    ]);
    await user.click(within(box).getByRole('button', { name: 'Remove T-205' }));
    expect(within(box).queryByText('T-205')).toBeNull();
    expect(lastPills()).toEqual([]);
  });

  it('holds at most 10 pills and says so', async () => {
    const { box, user } = await openBox();
    for (let i = 0; i < 10; i++) {
      await user.click(within(box).getByRole('button', { name: 'Context' }));
      const dialog = await screen.findByRole('dialog', { name: 'Add context' });
      await user.type(within(dialog).getByRole('textbox', { name: 'Search for context' }), 'e');
      const options = await within(dialog).findAllByRole('button', { name: /^[A-Z]+-\d+/ });
      const next = options.find((o) => !(o as HTMLButtonElement).disabled);
      if (!next) throw new Error('no option left to add');
      await user.click(next);
      await waitFor(() => {
        expect(screen.queryByRole('dialog', { name: 'Add context' })).toBeNull();
      });
    }
    expect(lastPills()).toHaveLength(10);
    await user.click(within(box).getByRole('button', { name: 'Context' }));
    const dialog = await screen.findByRole('dialog', { name: 'Add context' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Search for context' }), 'e');
    const options = await within(dialog).findAllByRole('button', { name: /^[A-Z]+-\d+/ });
    expect(options.every((o) => (o as HTMLButtonElement).disabled)).toBe(true);
    expect(within(dialog).getByText('10 pills is the most one message can carry.')).toBeVisible();
    // A `[[` pick adds nothing either.
    await user.keyboard('{Escape}');
    const input = within(box).getByRole('textbox', { name: 'Describe one' });
    await user.type(input, '[[[[growth');
    const list = screen.queryByRole('listbox', { name: 'References' });
    if (list) await user.click(within(list).getByRole('option', { name: /M-41/ }));
    expect(lastPills()).toHaveLength(10);
    expect(lastPills().some((p) => p.ref === 'M-41')).toBe(false);
  });
});

describe("Home's box: dictation (plan E2, ADR-0127)", () => {
  it('inserts dictated words at the caret, with the moved fake recognizer', async () => {
    uninstall = installFakeRecognizer();
    const { box, user } = await openBox();
    const input = within(box).getByRole<HTMLTextAreaElement>('textbox', { name: 'Describe one' });
    await user.type(input, 'Fix now');
    const mic = await within(box).findByRole('button', { name: 'Dictate' });
    input.setSelectionRange(3, 3);
    await user.click(mic);
    await waitFor(() => {
      expect(FakeRecognizer.instances[0]?.start).toHaveBeenCalled();
    });
    const rec = FakeRecognizer.instances[0];
    if (!rec) throw new Error('no recognizer');
    act(() => {
      rec.emit([['the export', true]]);
    });
    expect(input).toHaveValue('Fix the export now');
    // Esc stops dictation.
    await user.type(input, '{Escape}');
    await waitFor(() => {
      expect(rec.stop).toHaveBeenCalled();
    });
  });
});

describe("Home's box: modes (plan E1, E13)", () => {
  const two = () => [recordingMode('one', { priority: 1 }), recordingMode('two', { priority: 2 })];
  const pressed = () =>
    within(screen.getByRole('group', { name: 'Mode' }))
      .getAllByRole('button')
      .filter((b) => b.getAttribute('aria-pressed') === 'true')
      .map((b) => b.textContent);

  it('starts on the first mode by priority and remembers the switch per user', async () => {
    const { user, services } = await openBox(two());
    expect(
      within(screen.getByRole('group', { name: 'Mode' }))
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Mode one', 'Mode two']);
    expect(pressed()).toEqual(['Mode one']);
    await user.click(screen.getByRole('button', { name: 'Mode two' }));
    expect(pressed()).toEqual(['Mode two']);
    expect(screen.getByRole('textbox', { name: 'Describe two' })).toBeVisible();
    expect(JSON.parse(localStorage.getItem('wrapt.home.mode') ?? 'null')).toEqual({
      user: services.user.id,
      mode: 'two',
    });
    cleanup();
    getDataLayer().dispose();
    setDataLayer(undefined);
    await openBox(two());
    expect(pressed()).toEqual(['Mode two']);
  });

  it("ignores another user's remembered mode and forgets the mode at sign-out", async () => {
    localStorage.setItem('wrapt.home.mode', JSON.stringify({ user: 'someone-else', mode: 'two' }));
    const { user } = await openBox(two());
    expect(pressed()).toEqual(['Mode one']);
    await user.click(screen.getByRole('button', { name: 'Mode two' }));
    expect(localStorage.getItem('wrapt.home.mode')).not.toBeNull();
    await clearClientState();
    expect(localStorage.getItem('wrapt.home.mode')).toBeNull();
  });

  it('never writes the mode for a guest', async () => {
    const { user } = await openBox(two(), 'guest');
    await user.click(screen.getByRole('button', { name: 'Mode two' }));
    expect(pressed()).toEqual(['Mode two']);
    expect(localStorage.getItem('wrapt.home.mode')).toBeNull();
  });

  it('leaves a mode whose availability is false out of the switch', async () => {
    localStorage.setItem('wrapt.home.mode', JSON.stringify({ user: 'u-member', mode: 'two' }));
    await openBox([
      recordingMode('one', { priority: 1 }),
      recordingMode('two', { priority: 2, useAvailability: () => ({ available: false }) }),
      recordingMode('three', { priority: 3 }),
    ]);
    expect(
      within(screen.getByRole('group', { name: 'Mode' }))
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Mode one', 'Mode three']);
    expect(pressed()).toEqual(['Mode one']);
  });

  it('keeps Send and the notice working when the current mode is clicked again', async () => {
    function Noticing(props: LaunchControlsProps) {
      const { text, setSubmit, setNotice } = props;
      useEffect(() => {
        setSubmit({
          ready: text.trim() !== '',
          pending: false,
          send: () => {
            sent({ mode: 'one', text, pills: [] });
          },
        });
      }, [text, setSubmit]);
      useEffect(() => {
        setNotice(<span>Mode one says so.</span>);
      }, [setNotice]);
      return null;
    }
    const { box, user } = await openBox([
      recordingMode('one', { priority: 1, Controls: Noticing }),
      recordingMode('two', { priority: 2 }),
    ]);
    await user.type(within(box).getByRole('textbox', { name: 'Describe one' }), 'Go');
    expect(await screen.findByText('Mode one says so.')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Mode one' }));
    expect(screen.getByText('Mode one says so.')).toBeVisible();
    const send = within(box).getByRole('button', { name: 'Send' });
    expect(send).toBeEnabled();
    await user.click(send);
    expect(sent).toHaveBeenCalledWith({ mode: 'one', text: 'Go', pills: [] });
  });

  it('keeps the text and the pills when the mode changes', async () => {
    const { box, user } = await openBox(two());
    await user.type(within(box).getByRole('textbox', { name: 'Describe one' }), 'Keep this');
    await user.click(screen.getByRole('button', { name: 'Mode two' }));
    expect(screen.getByRole('textbox', { name: 'Describe two' })).toHaveValue('Keep this');
  });
});

describe("Home's box: sending (plan E13)", () => {
  it('sends on Enter and adds a line on Shift+Enter', async () => {
    const { box, user } = await openBox();
    const input = within(box).getByRole('textbox', { name: 'Describe one' });
    await user.type(input, 'Hello');
    await user.keyboard('{Shift>}{Enter}{/Shift}');
    expect(input).toHaveValue('Hello\n');
    expect(sent).not.toHaveBeenCalled();
    await user.keyboard('{Enter}');
    expect(sent).toHaveBeenCalledTimes(1);
    expect(sent).toHaveBeenCalledWith({ mode: 'one', text: 'Hello\n', pills: [] });
  });

  it('does not send while the [[ list is open: Enter picks', async () => {
    const { box, user } = await openBox();
    const input = within(box).getByRole('textbox', { name: 'Describe one' });
    await user.type(input, 'See [[[[growth');
    await screen.findByRole('listbox', { name: 'References' });
    await user.keyboard('{Enter}');
    expect(sent).not.toHaveBeenCalled();
    expect(lastPills().map((p) => p.ref)).toEqual(['M-41']);
  });

  it('enables Send only when the mode is ready, and Send sends', async () => {
    const { box, user } = await openBox();
    const send = within(box).getByRole('button', { name: 'Send' });
    expect(send).toBeDisabled();
    await user.keyboard('{Enter}');
    expect(sent).not.toHaveBeenCalled();
    await user.type(within(box).getByRole('textbox', { name: 'Describe one' }), 'Go');
    expect(send).toBeEnabled();
    await user.click(send);
    expect(sent).toHaveBeenCalledWith({ mode: 'one', text: 'Go', pills: [] });
  });

  it('locks the box while a send is in flight', async () => {
    function Pending({ setSubmit }: LaunchControlsProps) {
      useEffect(() => {
        setSubmit({ ready: true, pending: true, send: () => undefined });
      }, [setSubmit]);
      return null;
    }
    const { box } = await openBox([recordingMode('one', { Controls: Pending })]);
    await waitFor(() => {
      expect(within(box).getByRole('textbox', { name: 'Describe one' })).toHaveAttribute(
        'readonly',
      );
    });
    expect(within(box).getByRole('button', { name: 'Send' })).toBeDisabled();
  });

  it("shows the mode's notice under the box", async () => {
    function Noticing({ setNotice }: LaunchControlsProps) {
      useEffect(() => {
        setNotice(<span>The thread will wait for a runner.</span>);
        return () => {
          setNotice(null);
        };
      }, [setNotice]);
      return null;
    }
    const { box } = await openBox([recordingMode('one', { Controls: Noticing })]);
    const notice = await screen.findByText('The thread will wait for a runner.');
    expect(box.contains(notice)).toBe(false);
    expect(box.compareDocumentPosition(notice) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});
