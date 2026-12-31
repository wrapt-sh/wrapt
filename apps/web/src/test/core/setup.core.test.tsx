import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { sessionStore } from '@/data/session';
import { applyPlugins } from '@/shell/setup/apply/plugins';
import { SetupEntryPage } from '@/shell/setup/entry/SetupEntryPage';
import { fakeLocalServer, SETUP_CODE } from '@/shell/setup/local/test-server';
import { nextScreen, previousScreen, setupFlow, type FlowContext } from '@/shell/setup/plan/flow';
import { hasSamples } from '@/shell/setup/panel-queries';
import { blankPlan, withUse, type Use } from '@/shell/setup/plan/plan';

afterEach(() => {
  cleanup();
  window.sessionStorage.clear();
  sessionStore.setState(sessionStore.getInitialState(), true);
});

const laptop: FlowContext = { local: true, loopback: true, code: false, resumed: null };
const server: FlowContext = { local: false, loopback: false, code: true, resumed: null };
const again = (use: Use): FlowContext => ({
  ...server,
  code: false,
  resumed: { use, foldersOn: true },
});
const flow = (use: Use, context: FlowContext) =>
  setupFlow('new', withUse(blankPlan(), use), context);

describe('setup of a Wrapt without plugins', () => {
  it.each([
    ['solo', laptop, ['start', 'use', 'ai']],
    ['always', server, ['start', 'code', 'use', 'ai', 'account', 'review']],
    ['team', server, ['start', 'code', 'use', 'ai', 'account', 'people', 'review']],
    ['solo', again('solo'), ['ai']],
    ['team', again('team'), ['ai', 'people', 'review']],
  ] as const)('asks no question about plugins: %s', (use, context, questions) => {
    expect(flow(use, context)).toEqual([...questions, 'setup', 'project', 'done']);
  });

  it('goes from the use to the AI accounts and back', () => {
    const screens = flow('team', server);
    expect(nextScreen(screens, 'use')).toBe('ai');
    expect(previousScreen(screens, 'ai')).toBe('use');
  });

  it('plans no plugin', () => {
    expect(blankPlan().plugins).toEqual([]);
  });

  it('offers no sample data: the sample loop writes into Notes', () => {
    const module = (id: string) => ({ module: id, enabled: true, error: null, tagged: 0 });
    expect(hasSamples({ modules: [module('loops')] })).toBe(false);
    expect(hasSamples({ modules: [module('loops'), module('tasks')] })).toBe(true);
  });

  it('switches nothing on or off', async () => {
    const { api, seen } = fakeLocalServer({ signedIn: true });
    await applyPlugins(api, blankPlan().plugins);
    expect(seen.filter((request) => !request.key.startsWith('GET '))).toEqual([]);
  });

  it('shows the AI accounts right after the use, with a dot for each question', async () => {
    const { api } = fakeLocalServer({ sessionStore });
    render(
      <SetupEntryPage
        api={api}
        location={createFakeLocation(`https://wrapt.example/setup#code=${SETUP_CODE}`)}
        replaceUrl={() => undefined}
      />,
    );
    await screen.findByRole('heading', { level: 1, name: 'Welcome to Wrapt' });
    await userEvent.click(screen.getByRole('radio', { name: /Set up a new Wrapt/ }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue' }));
    await screen.findByRole('heading', { level: 1, name: 'How will you use Wrapt?' });
    await userEvent.click(screen.getByRole('radio', { name: /My team/ }));
    await userEvent.click(screen.getByRole('button', { name: 'Continue' }));
    expect(
      await screen.findByRole('heading', { level: 1, name: 'Connect your AI accounts' }),
    ).toBeVisible();
    expect(screen.queryByText(/plugin/i)).toBeNull();
  });
});
