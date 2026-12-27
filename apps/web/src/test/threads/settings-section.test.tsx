import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockState } from '@/mocks/state';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Admin > Threads (D11, E3): the defaults for new threads. Each change is one PATCH of a runtime
 * setting with If-Match; a refused step-up opens the shell's flow, a 412 refetches and says so.
 */
setupThreadsWorld();

interface Sent {
  method: string;
  url: string;
  ifMatch: string | null;
  body: string;
}
let sent: Sent[] = [];
const setting = (key: string) => {
  const found = mockState.system.settings.find((s) => s.key === key);
  if (!found) throw new Error(key);
  return found;
};

beforeEach(() => {
  sent = [];
  server.events.on('request:start', ({ request }) => {
    if (request.method !== 'PATCH') return;
    void request
      .clone()
      .text()
      .then((body) => {
        sent.push({
          method: request.method,
          url: new URL(request.url).pathname,
          ifMatch: request.headers.get('If-Match'),
          body,
        });
      });
  });
});
afterEach(() => {
  server.events.removeAllListeners();
});

describe('Admin > Threads', () => {
  it('shows the current defaults', async () => {
    const { router } = await open('/admin/threads.settings');
    expect(router.state.location.pathname).toBe('/admin/threads.settings');
    expect(await screen.findByText('New threads')).toBeVisible();
    expect(await screen.findByText('Default agent')).toBeVisible();
    expect(screen.getByText('Default machine')).toBeVisible();
    expect(screen.getByText('The size a new thread starts with.')).toBeVisible();
    const agent = screen.getByRole('group', { name: 'Default agent' });
    expect(within(agent).getByRole('button', { name: 'Claude Code' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(within(agent).getByRole('button', { name: 'Codex' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    expect(screen.getByRole('combobox', { name: 'Default machine' })).toHaveTextContent(
      '4 vCPU · 16 GB',
    );
  });

  it('changes the default agent with If-Match and says so', async () => {
    const user = userEvent.setup();
    await open('/admin/threads.settings');
    const agent = await screen.findByRole('group', { name: 'Default agent' });
    await user.click(within(agent).getByRole('button', { name: 'Codex' }));
    await waitFor(() => {
      expect(sent).toHaveLength(1);
    });
    expect(sent[0]).toMatchObject({
      url: '/api/v1/admin/settings/threads.default_agent',
      ifMatch: '"1"',
    });
    expect(JSON.parse(sent[0]?.body ?? '{}')).toEqual({ value: 'codex' });
    expect(await screen.findByText('New threads now default to Codex')).toBeVisible();
    expect(setting('threads.default_agent').effective).toBe('codex');
    await waitFor(() => {
      expect(within(agent).getByRole('button', { name: 'Codex' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
  });

  it('offers OpenCode as the default agent and says what it needs (OS5c-1)', async () => {
    const user = userEvent.setup();
    await open('/admin/threads.settings');
    const agent = await screen.findByRole('group', { name: 'Default agent' });
    expect(
      within(agent)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Claude Code', 'Codex', 'OpenCode']);
    expect(
      screen.getByText(/OpenCode needs an Anthropic or OpenAI API key in AI accounts\./),
    ).toBeVisible();
    expect(screen.queryByText(/Both agents/)).toBeNull();
    await user.click(within(agent).getByRole('button', { name: 'OpenCode' }));
    await waitFor(() => {
      expect(sent).toHaveLength(1);
    });
    expect(JSON.parse(sent[0]?.body ?? '{}')).toEqual({ value: 'opencode' });
    expect(await screen.findByText('New threads now default to OpenCode')).toBeVisible();
    await waitFor(() => {
      expect(within(agent).getByRole('button', { name: 'OpenCode' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
  });

  it('changes the default machine and says so', async () => {
    const user = userEvent.setup();
    await open('/admin/threads.settings');
    await user.click(await screen.findByRole('combobox', { name: 'Default machine' }));
    await user.click(await screen.findByRole('option', { name: '8 vCPU · 32 GB' }));
    await waitFor(() => {
      expect(sent).toHaveLength(1);
    });
    expect(sent[0]?.url).toBe('/api/v1/admin/settings/threads.default_size');
    expect(JSON.parse(sent[0]?.body ?? '{}')).toEqual({ value: '8x32' });
    expect(await screen.findByText('New threads now start on 8 vCPU · 32 GB')).toBeVisible();
  });

  it('offers only the three machine sizes', async () => {
    const user = userEvent.setup();
    await open('/admin/threads.settings');
    await user.click(await screen.findByRole('combobox', { name: 'Default machine' }));
    const options = await screen.findAllByRole('option');
    expect(options.map((o) => o.textContent)).toEqual([
      '2 vCPU · 8 GB',
      '4 vCPU · 16 GB',
      '8 vCPU · 32 GB',
    ]);
  });

  it('refetches on 412 and says what changed', async () => {
    const user = userEvent.setup();
    await open('/admin/threads.settings');
    const agent = await screen.findByRole('group', { name: 'Default agent' });
    // Someone else set Codex after this page loaded.
    const stored = setting('threads.default_agent');
    stored.effective = 'codex';
    stored.value = 'codex';
    stored.version = 2;
    await user.click(within(agent).getByRole('button', { name: 'Codex' }));
    expect(await screen.findByText('Changed by someone else')).toBeVisible();
    expect(screen.getByText('New threads now default to Codex.')).toBeVisible();
    await waitFor(() => {
      expect(within(agent).getByRole('button', { name: 'Codex' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
  });

  it('opens the shell step-up flow when the server wants a recent sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    const { router } = await open('/admin/threads.settings');
    const agent = await screen.findByRole('group', { name: 'Default agent' });
    await user.click(within(agent).getByRole('button', { name: 'Codex' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent(router.state.location.href)}`,
    );
    expect(setting('threads.default_agent').effective).toBe('claude');
    expect(within(agent).getByRole('button', { name: 'Claude Code' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(screen.getByRole('button', { name: 'Not now' }));
    expect(screen.queryByText("Confirm it's you")).toBeNull();
  });

  it('is for admins only', async () => {
    await open('/admin/threads.settings', { user: 1 });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.queryByText('New threads')).toBeNull();
  });
});

describe('the Admin menu with the real modules (D11)', () => {
  it('lists Threads, Skills, Account pool and Runners under Agents (admin-menu-groups D1)', async () => {
    await open('/admin/threads.settings');
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    const agents = await within(nav).findByRole('list', { name: 'Agents' });
    const links = within(agents).getAllByRole('link');
    expect(links.map((a) => a.textContent)).toEqual([
      'Threads',
      'Skills',
      'Account pool',
      'Runners',
    ]);
    expect(links.map((a) => a.getAttribute('href'))).toEqual([
      '/admin/threads.settings',
      '/admin/threads.skills',
      '/admin/threads.pool',
      '/admin/threads.runners',
    ]);
  });
});
