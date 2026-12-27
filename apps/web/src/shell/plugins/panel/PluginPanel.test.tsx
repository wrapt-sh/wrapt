import type { FrameWindowLike } from '@wrapt/plugin-panel-sdk/host';
import type { MessagePortLike } from '@wrapt/plugin-panel-sdk';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createStubApi, type RequestOptions } from '@/data/api';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects, setCommittedSlug } from '@/shell/projects/store';
import { PluginPanel } from './PluginPanel';

type Listener = (event: { data: unknown }) => void;

/** The host's end of a channel, for tests: `emit` plays the panel posting on its own port. */
class FakePort implements MessagePortLike {
  closed = false;
  readonly sent: Record<string, unknown>[] = [];
  private readonly listeners = new Set<Listener>();

  postMessage(message: unknown): void {
    this.sent.push(message as Record<string, unknown>);
  }
  close(): void {
    this.closed = true;
  }
  addEventListener(_type: 'message', listener: Listener): void {
    this.listeners.add(listener);
  }
  removeEventListener(_type: 'message', listener: Listener): void {
    this.listeners.delete(listener);
  }
  emit(data: unknown): void {
    if (this.closed) return;
    for (const listener of [...this.listeners]) listener({ data });
  }
}

interface Made {
  port: FakePort;
  nonce: string;
  frame: FrameWindowLike;
}

function channels() {
  const made: Made[] = [];
  const create = (frame: FrameWindowLike) => {
    const port = new FakePort();
    const nonce = `nonce-${String(made.length + 1)}`;
    made.push({ port, nonce, frame });
    return { port, nonce };
  };
  return { made, create };
}

const URL_OF = 'https://scoring.acme.example/panels/overview';
const TITLE = 'Scoring overview';

function setup(props: Partial<Parameters<typeof PluginPanel>[0]> = {}) {
  const channel = channels();
  const request = vi.fn<
    (method: string, path: string, options?: RequestOptions) => Promise<unknown>
  >(() =>
    Promise.resolve({
      data: {
        collection: 'scores',
        key: 'k',
        doc: { score: 1 },
        version: 1,
        project_id: 'p',
        updated_at: '2026-11-24T10:00:00Z',
      },
      response: new Response(null, { status: 200 }),
    }),
  );
  const onNavigate = vi.fn<(path: string) => void>();
  const view = render(
    <PluginPanel
      plugin="acme.scoring"
      title={TITLE}
      url={URL_OF}
      api={createStubApi({ request: request as never })}
      onNavigate={onNavigate}
      createChannel={channel.create}
      {...props}
    />,
  );
  return { ...channel, request, onNavigate, view };
}

const frame = () => screen.getByTitle(TITLE);
const load = () => {
  fireEvent.load(frame());
};
const req = (type: string, nonce: string, payload?: unknown, id = 'r1') => ({
  v: 1,
  id,
  type,
  nonce,
  ...(payload === undefined ? {} : { payload }),
});

beforeEach(() => {
  resetProjects();
  document.documentElement.removeAttribute('data-theme');
});
afterEach(() => {
  resetProjects();
  document.documentElement.removeAttribute('data-theme');
});

describe('the iframe', () => {
  it('is sandboxed with allow-scripts only and sends no referrer', () => {
    setup();
    const el = frame();
    expect(el.tagName).toBe('IFRAME');
    expect(el.getAttribute('sandbox')).toBe('allow-scripts');
    expect(el.getAttribute('referrerpolicy')).toBe('no-referrer');
    expect(el.getAttribute('allow')).toBe('');
    expect(el.getAttribute('src')).toBe(URL_OF);
    for (const forbidden of [
      'allow-same-origin',
      'allow-forms',
      'allow-popups',
      'allow-top-navigation',
      'allow-modals',
    ]) {
      expect(el.getAttribute('sandbox')).not.toContain(forbidden);
    }
  });

  it('names the host and the sandbox in the caption, never a raw id', () => {
    setup();
    expect(screen.getByText('Hosted by scoring.acme.example · sandboxed')).toBeInTheDocument();
    expect(screen.getByRole('region', { name: `${TITLE} (sandboxed plugin panel)` })).toBeVisible();
    expect(screen.queryByText('acme.scoring')).toBeNull();
  });

  it('shows a loading skeleton until the first load', () => {
    setup();
    expect(screen.getByLabelText('Loading panel')).toBeInTheDocument();
    load();
    expect(screen.queryByLabelText('Loading panel')).toBeNull();
  });
});

describe('the handshake', () => {
  it('hands the frame window a channel on load and answers over the port', async () => {
    const { made } = setup();
    expect(made).toHaveLength(0);
    load();
    expect(made).toHaveLength(1);
    const [first] = made;
    first?.port.emit(req('theme.get', 'nonce-1'));
    await waitFor(() => {
      expect(first?.port.sent).toHaveLength(1);
    });
    expect(first?.port.sent[0]).toEqual({
      v: 1,
      id: 'r1',
      type: 'response',
      nonce: 'nonce-1',
      ok: true,
      payload: 'light',
    });
  });

  it('closes the old port and mints a new nonce on every load', async () => {
    const { made } = setup();
    load();
    load();
    expect(made).toHaveLength(2);
    expect(made[0]?.port.closed).toBe(true);
    expect(made[1]?.port.closed).toBe(false);
    expect(made[0]?.nonce).not.toBe(made[1]?.nonce);
    // The new port ignores the old nonce and answers the new one.
    made[1]?.port.emit(req('theme.get', 'nonce-1', undefined, 'old'));
    made[1]?.port.emit(req('theme.get', 'nonce-2', undefined, 'new'));
    await waitFor(() => {
      expect(made[1]?.port.sent).toHaveLength(1);
    });
    expect(made[1]?.port.sent[0]).toMatchObject({ id: 'new', ok: true });
  });

  it('closes the port when it unmounts', () => {
    const { made, view } = setup();
    load();
    view.unmount();
    expect(made[0]?.port.closed).toBe(true);
  });

  it('ignores a message posted on the window instead of the port', async () => {
    const { made, onNavigate } = setup();
    load();
    act(() => {
      window.dispatchEvent(
        new MessageEvent('message', { data: req('navigate', 'nonce-1', { path: '/tasks' }) }),
      );
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(made[0]?.port.sent).toEqual([]);
    expect(onNavigate).not.toHaveBeenCalled();
  });

  it('ignores a request with the wrong nonce', async () => {
    const { made, onNavigate } = setup();
    load();
    made[0]?.port.emit(req('navigate', 'guessed', { path: '/tasks' }));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(made[0]?.port.sent).toEqual([]);
    expect(onNavigate).not.toHaveBeenCalled();
  });

  it('answers an oversize message with too_large and an unknown type with unknown_type', async () => {
    const { made } = setup();
    load();
    made[0]?.port.emit(
      req('data.put', 'nonce-1', { collection: 'c', key: 'k', doc: 'x'.repeat(70 * 1024) }, 'big'),
    );
    made[0]?.port.emit(req('cookie.get', 'nonce-1', undefined, 'odd'));
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(2);
    });
    expect(made[0]?.port.sent).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          id: 'big',
          ok: false,
          error: expect.objectContaining({ code: 'too_large' }) as unknown,
        }),
        expect.objectContaining({
          id: 'odd',
          ok: false,
          error: expect.objectContaining({ code: 'unknown_type' }) as unknown,
        }),
      ]),
    );
  });
});

describe('requests', () => {
  it('refuses a navigation outside the allow-list with forbidden_path', async () => {
    const { made, onNavigate } = setup();
    load();
    made[0]?.port.emit(req('navigate', 'nonce-1', { path: 'https://evil.example/' }, 'bad'));
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(1);
    });
    expect(made[0]?.port.sent[0]).toMatchObject({
      id: 'bad',
      ok: false,
      error: { code: 'forbidden_path' },
    });
    expect(onNavigate).not.toHaveBeenCalled();
  });

  it('navigates to a Wrapt path', async () => {
    const { made, onNavigate } = setup();
    load();
    made[0]?.port.emit(req('navigate', 'nonce-1', { path: '/tasks/T-1' }));
    await waitFor(() => {
      expect(onNavigate).toHaveBeenCalledWith('/tasks/T-1');
    });
  });

  it('answers theme.get with the resolved theme and pushes a change', async () => {
    document.documentElement.setAttribute('data-theme', 'dark');
    const { made } = setup();
    load();
    made[0]?.port.emit(req('theme.get', 'nonce-1'));
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(1);
    });
    expect(made[0]?.port.sent[0]).toMatchObject({ ok: true, payload: 'dark' });
    act(() => {
      document.documentElement.setAttribute('data-theme', 'light');
    });
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(2);
    });
    expect(made[0]?.port.sent[1]).toMatchObject({
      type: 'event',
      name: 'theme',
      payload: 'light',
      nonce: 'nonce-1',
    });
  });

  it('resizes the frame within 120 and 4000 pixels', async () => {
    const { made } = setup();
    load();
    made[0]?.port.emit(req('resize', 'nonce-1', { height: 99999 }, 'a'));
    await waitFor(() => {
      expect(frame().style.height).toBe('4000px');
    });
    made[0]?.port.emit(req('resize', 'nonce-1', { height: 5 }, 'b'));
    await waitFor(() => {
      expect(frame().style.height).toBe('120px');
    });
  });

  it('forwards data calls to panel-data only, with the project, and posts no credential', async () => {
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [
        {
          id: '019a0000-0000-7000-8000-000000000001',
          slug: 'alpha',
          name: 'Alpha',
          role: 'member',
          modules: [],
        },
      ],
    });
    setCommittedSlug('alpha');
    const { made, request } = setup();
    load();
    made[0]?.port.emit(req('data.get', 'nonce-1', { collection: 'scores', key: 'k' }, 'g'));
    made[0]?.port.emit(req('data.list', 'nonce-1', { collection: 'scores' }, 'l'));
    made[0]?.port.emit(req('project.get', 'nonce-1', undefined, 'p'));
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(3);
    });
    expect(request.mock.calls.length).toBeGreaterThan(0);
    for (const call of request.mock.calls) {
      expect(call[1]).toContain('/panel-data/');
      expect(call[2]?.query).toMatchObject({ project: 'alpha' });
    }
    expect(JSON.stringify(made[0]?.port.sent)).not.toMatch(
      /token|authorization|cookie|csrf|bearer/i,
    );
  });
});

describe('a panel that does not answer', () => {
  it('shows the unreachable state with Retry, and Retry mounts a fresh frame', async () => {
    const { made } = setup({ unreachableMs: 30 });
    const first = frame();
    load();
    expect(
      await screen.findByRole('heading', { name: `${TITLE} is not reachable` }),
    ).toBeInTheDocument();
    expect(screen.getByText(/scoring\.acme\.example did not answer in time/)).toBeInTheDocument();
    expect(screen.queryByTitle(TITLE)).toBeNull();
    // The port closes in the effect cleanup, which React may run after the frame leaves the DOM.
    await waitFor(() => {
      expect(made[0]?.port.closed).toBe(true);
    });
    // A synchronous click, so the assertions run before the fresh frame's own 30 ms unreachable
    // timer can fire on a slow runner and bring the unreachable state back (`userEvent` awaits
    // between the click and the next line).
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(screen.getByTitle(TITLE)).not.toBe(first);
    expect(screen.getByLabelText('Loading panel')).toBeInTheDocument();
  });

  it('treats the first valid request as connected', async () => {
    const { made } = setup({ unreachableMs: 40 });
    load();
    made[0]?.port.emit(req('theme.get', 'nonce-1'));
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(1);
    });
    await new Promise((resolve) => setTimeout(resolve, 120));
    expect(screen.queryByRole('heading', { name: /is not reachable/ })).toBeNull();
    expect(screen.getByTitle(TITLE)).toBeInTheDocument();
  });

  it('treats the ready acknowledgement as connected, answers it ok and never shows unreachable', () => {
    vi.useFakeTimers();
    try {
      const { made } = setup();
      load();
      made[0]?.port.emit(req('ready', 'nonce-1', undefined, 'ready'));
      act(() => {
        vi.advanceTimersByTime(11_000);
      });
      expect(screen.queryByRole('heading', { name: /is not reachable/ })).toBeNull();
      expect(screen.getByTitle(TITLE)).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('answers the ready acknowledgement with ok', async () => {
    const { made } = setup();
    load();
    made[0]?.port.emit(req('ready', 'nonce-1', undefined, 'ready'));
    await waitFor(() => {
      expect(made[0]?.port.sent).toHaveLength(1);
    });
    expect(made[0]?.port.sent[0]).toMatchObject({ id: 'ready', type: 'response', ok: true });
  });

  it('does not count a message with the wrong nonce as connected', async () => {
    const { made } = setup({ unreachableMs: 40 });
    load();
    made[0]?.port.emit(req('theme.get', 'guessed'));
    expect(
      await screen.findByRole('heading', { name: `${TITLE} is not reachable` }),
    ).toBeInTheDocument();
  });

  it('offers plugin settings only when asked to', async () => {
    const onOpenSettings = vi.fn();
    setup({ unreachableMs: 20, onOpenSettings });
    await userEvent.click(await screen.findByRole('button', { name: 'Open plugin settings' }));
    expect(onOpenSettings).toHaveBeenCalledOnce();
  });
});

describe('a frame the page policy blocks', () => {
  const violation = (effectiveDirective: string, blockedURI: string) => {
    act(() => {
      document.dispatchEvent(
        Object.assign(new Event('securitypolicyviolation'), { effectiveDirective, blockedURI }),
      );
    });
  };

  it('shows Reload to open this panel with a Reload button for a frame-src violation', async () => {
    const onReload = vi.fn();
    setup({ onReload });
    violation('frame-src', 'https://scoring.acme.example');
    expect(
      await screen.findByRole('heading', { name: 'Reload to open this panel' }),
    ).toBeInTheDocument();
    expect(
      screen.getByText(
        /scoring\.acme\.example was added after this page loaded, so the browser keeps it blocked\. Reload the page to open Scoring overview\./,
      ),
    ).toBeInTheDocument();
    expect(screen.queryByTitle(TITLE)).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(onReload).toHaveBeenCalledOnce();
  });

  it('also reacts to a child-src violation that carries a path', async () => {
    setup();
    violation('child-src', URL_OF);
    expect(
      await screen.findByRole('heading', { name: 'Reload to open this panel' }),
    ).toBeInTheDocument();
  });

  it('ignores another origin and another directive', () => {
    setup();
    violation('frame-src', 'https://other.example');
    violation('script-src', 'https://scoring.acme.example');
    violation('frame-src', 'inline');
    expect(screen.queryByRole('heading', { name: 'Reload to open this panel' })).toBeNull();
    expect(screen.getByTitle(TITLE)).toBeInTheDocument();
  });

  it('never shows the unreachable state afterwards', async () => {
    setup({ unreachableMs: 30 });
    violation('frame-src', 'https://scoring.acme.example');
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(screen.queryByText(/is not reachable/)).toBeNull();
    expect(screen.getByRole('heading', { name: 'Reload to open this panel' })).toBeInTheDocument();
  });

  it('stops listening when it unmounts', () => {
    const { view } = setup();
    view.unmount();
    expect(() => {
      violation('frame-src', 'https://scoring.acme.example');
    }).not.toThrow();
  });
});
