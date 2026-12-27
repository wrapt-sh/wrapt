import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockThreads } from '@/mocks/threads';
import { open, setupThreadsWorld } from './harness';

/* The provisioning block (TC2): one collapsed line at the start of the conversation. */
setupThreadsWorld();

const toggle = (name: RegExp) => screen.findByRole('button', { name });
const list = () => screen.queryByRole('list', { name: 'Starting the machine' });

describe('the provisioning block', () => {
  it('is collapsed by default and names the running step while the machine starts', async () => {
    await open('/threads/TH-8');
    const button = await toggle(/Provisioning thread/);
    expect(button).toHaveAttribute('aria-expanded', 'false');
    const running = mockThreads.threads
      .get('TH-8')
      ?.thread.steps.find((s) => s.state === 'running');
    expect(running).toBeDefined();
    expect(button).toHaveTextContent(`· ${running?.label ?? ''}`);
    expect(list()).toBeNull();
  });

  it('opens the step list with a click and keeps it open after a remount', async () => {
    const user = userEvent.setup();
    const first = await open('/threads/TH-8');
    await user.click(await toggle(/Provisioning thread/));
    const steps = within(await screen.findByRole('list', { name: 'Starting the machine' }));
    expect(steps.getAllByRole('listitem').length).toBeGreaterThan(3);
    first.unmount();
    await open('/threads/TH-8');
    expect(await toggle(/Provisioning thread/)).toHaveAttribute('aria-expanded', 'true');
    expect(await screen.findByRole('list', { name: 'Starting the machine' })).toBeVisible();
  });

  it('opens itself when a step failed', async () => {
    await open('/threads/TH-7');
    const button = await toggle(/Provisioning thread failed/);
    expect(button).toHaveAttribute('aria-expanded', 'true');
    const items = within(await screen.findByRole('list', { name: 'Starting the machine' }));
    expect(items.getAllByRole('listitem').map((i) => i.dataset['state'])).toContain('failed');
  });

  it('stays open on a click while a step is failed, and stores nothing', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-7');
    const button = await toggle(/Provisioning thread failed/);
    await user.click(button);
    expect(button).toHaveAttribute('aria-expanded', 'true');
    expect(list()).toBeVisible();
    // Nothing stored "closed", so the block stays open after the failure is gone.
    expect(Object.values(sessionStorage)).not.toContain('0');
  });

  it('gives a start under a minute with one decimal, as the mockup', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    const steps = rec.thread.steps;
    steps.forEach((s) => {
      s.state = 'done';
    });
    const [first, last] = [steps[0], steps.at(-1)];
    if (!first || !last) throw new Error('fixture');
    first.started_at = '2026-10-25T10:00:00.000Z';
    last.finished_at = '2026-10-25T10:00:09.800Z';
    await open('/threads/TH-1');
    expect(await toggle(/Provisioned thread/)).toHaveTextContent('· 9.8 s');
  });

  it('shows the time it took once the machine is up', async () => {
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture');
    const steps = rec.thread.steps;
    steps.forEach((s) => {
      s.state = 'done';
    });
    const [first, last] = [steps[0], steps.at(-1)];
    if (!first || !last) throw new Error('fixture');
    first.started_at = '2026-10-25T10:00:00.000Z';
    last.finished_at = '2026-10-25T10:01:05.000Z';
    await open('/threads/TH-1');
    const button = await toggle(/Provisioned thread/);
    expect(button).toHaveTextContent('· 1 min 5 s');
    expect(button).toHaveAttribute('aria-expanded', 'false');
    expect(list()).toBeNull();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /Provisioned thread/ })).toBeVisible();
    });
  });

  it('leaves the queued card as it is, without a block', async () => {
    await open('/threads/TH-9');
    expect(await screen.findByText(/Queued: position 1/)).toBeVisible();
    expect(screen.queryByRole('button', { name: /Provision/ })).toBeNull();
  });
});
