import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  advanceMockThread,
  completeMockTurn,
  mockThreads,
  playMockTurn,
  resetMockThreads,
} from '@/mocks/threads';
import { connected, resetWorld, startApp, stopAllApps } from './widget-app';

/*
 * Maya's day in Threads (AG6b D16), over the real app, the MSW worker and its socket in Chromium:
 * she starts a thread, watches the machine come up, talks to the agent, answers an approval, looks
 * at the console and finishes the thread with a result. Time does not run: the mock's helpers
 * move the provisioning steps and play the agent's turn.
 */

const TIMEOUT = { timeout: 15_000 };

beforeEach(async () => {
  await resetWorld();
  resetMockThreads();
});
afterEach(() => {
  stopAllApps();
  resetMockThreads();
});

/** The mock server moves on (a step, a turn): outside React, as the real server's feed would. */
function server(step: () => void): void {
  act(step);
}

function newestKey(): string {
  const keys = [...mockThreads.threads.keys()].sort(
    (a, b) => Number(a.slice(3)) - Number(b.slice(3)),
  );
  const key = keys.at(-1);
  if (!key) throw new Error('no threads');
  return key;
}

describe('Threads journey (AG6b D16)', { timeout: 120_000 }, () => {
  it('starts a thread in a project with no goal, opens Info, talks to the agent, answers an approval, uses the console and finishes with a result', async () => {
    const user = userEvent.setup();
    await startApp('/threads');
    // The app starts the worker in `mock` mode, with autoplay on; this journey moves time itself.
    mockThreads.autoplay = false;
    await connected();
    // `/threads` is the new-thread composer (TC3); it does not hand over to an open thread.
    const box = await screen.findByRole('textbox', { name: 'Message for a new thread' }, TIMEOUT);

    // 1. Start a thread from the composer: the first message, the current project, the default agent.
    await user.type(box, 'Check the links in the docs{Enter}');
    await waitFor(() => {
      expect(screen.queryByRole('textbox', { name: 'Message for a new thread' })).toBeNull();
    }, TIMEOUT);
    const key = newestKey();
    const created = mockThreads.writes.find((w) => w.path === '/api/v1/threads');
    expect(created?.body).toMatchObject({
      message: 'Check the links in the docs',
      project: expect.any(String) as unknown,
    });
    expect(created?.body).not.toHaveProperty('goal');
    expect(created?.body).not.toHaveProperty('agent');
    expect(mockThreads.threads.get(key)?.thread.goal).toBe('Check the links in the docs');

    // 2. The machine comes up, step by step: the collapsed provisioning line opens to its steps.
    server(() => advanceMockThread(key));
    await user.click(await screen.findByRole('button', { name: /Provisioning thread/ }, TIMEOUT));
    const steps = await screen.findByRole('list', { name: 'Starting the machine' }, TIMEOUT);
    const states = () =>
      within(steps)
        .getAllByRole('listitem')
        .map((item) => item.dataset['state']);
    server(() => advanceMockThread(key));
    await waitFor(() => {
      expect(states()).toContain('running');
    }, TIMEOUT);
    for (let guard = 0; guard < 40; guard++) {
      const status = mockThreads.threads.get(key)?.thread.status;
      if (status !== 'queued' && status !== 'provisioning') break;
      server(() => advanceMockThread(key));
    }
    // The line then says how long it took; the steps stay open, as Maya left them.
    expect(
      await screen.findByRole('button', { name: /Provisioned thread/ }, TIMEOUT),
    ).toHaveAttribute('aria-expanded', 'true');
    // The agent starts its first turn; let it end so the thread waits for Maya.
    server(() => {
      completeMockTurn(key);
    });
    const composer = await screen.findByLabelText('Message Claude Code', undefined, TIMEOUT);

    // Info opens from the menu, first item: the project, the machine, no account, no data sources.
    expect(screen.queryByRole('complementary', { name: 'Thread info' })).toBeNull();
    await user.click(await screen.findByRole('button', { name: 'Thread actions' }, TIMEOUT));
    await user.click(await screen.findByRole('menuitem', { name: 'Info' }));
    const info = within(await screen.findByRole('complementary', { name: 'Thread info' }, TIMEOUT));
    await info.findByRole('heading', { name: 'Project' });
    const headings = info.getAllByRole('heading').map((h) => h.textContent);
    expect(headings).toEqual(expect.arrayContaining(['Project', 'Machine', 'Members']));
    expect(headings).not.toContain('Company data');
    expect(info.queryByText('Account')).toBeNull();
    expect(info.getByText('Acme')).toBeVisible();
    await user.click(info.getByRole('button', { name: 'Close info' }));
    await waitFor(() => {
      expect(screen.queryByRole('complementary', { name: 'Thread info' })).toBeNull();
    }, TIMEOUT);

    // 3. She sends a message and the scripted agent answers.
    await user.type(composer, 'Please start with the README{Enter}');
    await screen.findByText('Please start with the README', undefined, TIMEOUT);
    server(() => {
      playMockTurn(key);
    });
    expect(await screen.findByText(/I looked at the repository/, undefined, TIMEOUT)).toBeVisible();
    expect(screen.getAllByText('rg TODO .').length).toBeGreaterThan(0);

    // 4. An approval on the fixture thread: Allow once.
    const waitingTitle = mockThreads.threads.get('TH-6')?.thread.title;
    if (!waitingTitle) throw new Error('approval fixture thread missing');
    await user.click(await screen.findByRole('link', { name: new RegExp(waitingTitle) }, TIMEOUT));
    const card = (await screen.findAllByRole('group', { name: 'Allow Bash?' }, TIMEOUT)).at(-1);
    if (!card) throw new Error('no approval card');
    await user.click(within(card).getByRole('button', { name: 'Allow once' }));
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)).toMatchObject({
        path: '/api/v1/threads/TH-6/approvals/ap-2:resolve',
        body: { decision: 'allow_once' },
      });
    }, TIMEOUT);
    await waitFor(() => {
      expect(card).toHaveTextContent('Allowed once by Maya Lind');
    }, TIMEOUT);

    // 5. Console view and back.
    const view = screen.getByRole('group', { name: 'View' });
    await user.click(within(view).getByRole('button', { name: 'Console' }));
    expect(await screen.findByRole('tabpanel', { name: 'Terminal' }, TIMEOUT)).toBeVisible();
    expect(screen.queryByText(/Chat and console are the same agent session/)).toBeNull();
    await user.click(within(view).getByRole('button', { name: 'Chat' }));
    await waitFor(() => {
      expect(screen.queryByRole('tabpanel', { name: 'Terminal' })).toBeNull();
    }, TIMEOUT);
    expect(within(view).getByRole('button', { name: 'Chat' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );

    // 6. Finish her own thread with a result; it moves under Done.
    const title = mockThreads.threads.get(key)?.thread.title ?? '';
    await user.click(
      await waitFor(() => {
        const link = screen
          .getAllByRole('link')
          .find((a) => a.getAttribute('href')?.startsWith(`/threads/${key}?`));
        if (!link) throw new Error(`the list has no link to ${key}`);
        return link;
      }, TIMEOUT),
    );
    await screen.findByLabelText('Message Claude Code', undefined, TIMEOUT);
    await user.click(await screen.findByRole('button', { name: 'Thread actions' }, TIMEOUT));
    await user.click(await screen.findByRole('menuitem', { name: 'Finish…' }));
    const finish = await screen.findByRole('dialog', { name: 'Finish thread' });
    await user.type(within(finish).getByRole('textbox', { name: 'Result' }), 'Two links fixed');
    await user.click(within(finish).getByRole('button', { name: 'Finish' }));
    await waitFor(() => {
      expect(mockThreads.threads.get(key)?.thread.status).toBe('done');
    }, TIMEOUT);
    // It leaves the Threads group for the collapsed Done group, which opens with its button.
    await waitFor(() => {
      const open = screen.getByRole('group', { name: 'Threads' });
      expect(within(open).queryByText(title)).toBeNull();
    }, TIMEOUT);
    const finished = await screen.findByRole('group', { name: 'Done' }, TIMEOUT);
    await user.click(within(finished).getByRole('button', { name: /^Done/ }));
    expect(await within(finished).findByText(title, undefined, TIMEOUT)).toBeVisible();
  });
});
