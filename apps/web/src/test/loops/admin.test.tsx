import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { mockState } from '@/mocks/state';
import { open, server, setupLoopsWorld, writesTo } from './harness';

setupLoopsWorld();

const PATH = '/admin/loops.freeze';
const section = () => screen.findByRole('region', { name: 'Loops' });
const active = () => [...mockLoops.loops.values()].filter((l) => l.status === 'active').length;
const frozen = () =>
  [...mockLoops.loops.values()].filter((l) => l.paused?.cause === 'frozen').length;

describe('Admin > Loops (AG7b F2, D13)', () => {
  it('lists the section in the Admin menu for an admin', async () => {
    await open(PATH);
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    expect(within(nav).getByRole('link', { name: 'Loops' })).toHaveAttribute('href', PATH);
    await section();
  });

  it('asks for the loops of every project, so the count loads', async () => {
    const urls: URL[] = [];
    const record = ({ request }: { request: Request }) => {
      const url = new URL(request.url);
      if (url.pathname === '/api/v1/loops') urls.push(url);
    };
    server.events.on('request:start', record);
    try {
      await open(PATH);
      await within(await section()).findByText('No loops are frozen');
    } finally {
      server.events.removeListener('request:start', record);
    }
    expect(urls.length).toBeGreaterThan(0);
    expect(urls.every((u) => u.searchParams.get('project') === 'all')).toBe(true);
  });

  it('is not there for a member', async () => {
    await open(PATH, { user: 1 });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Freeze loops' })).toBeNull();
  });

  it('says that nothing is frozen, and offers Freeze loops but not Unfreeze', async () => {
    await open(PATH);
    const s = within(await section());
    expect(await s.findByText('No loops are frozen')).toBeInTheDocument();
    expect(s.getByRole('button', { name: 'Freeze loops' })).toBeEnabled();
    expect(s.queryByRole('button', { name: 'Unfreeze' })).toBeNull();
  });

  it('freezes with a note, then shows the count and Unfreeze', async () => {
    const before = active();
    const user = userEvent.setup();
    await open(PATH);
    const s = within(await section());
    await s.findByText('No loops are frozen');
    await user.type(s.getByRole('textbox', { name: 'Note' }), 'Audit week');
    await user.click(s.getByRole('button', { name: 'Freeze loops' }));
    await waitFor(() => {
      expect(writesTo('/loops:freeze')).toHaveLength(1);
    });
    expect(writesTo('/loops:freeze')[0]?.body).toEqual({ reason: 'Audit week' });
    expect(await s.findByText(`${String(before)} loops are frozen`)).toBeInTheDocument();
    expect(s.getByRole('status')).toHaveTextContent(`Froze ${String(before)} loops`);
    expect(s.getByRole('button', { name: 'Unfreeze' })).toBeEnabled();
    expect(frozen()).toBe(before);
  });

  it('freezes without a note', async () => {
    const user = userEvent.setup();
    await open(PATH);
    const s = within(await section());
    await s.findByText('No loops are frozen');
    await user.click(s.getByRole('button', { name: 'Freeze loops' }));
    await waitFor(() => {
      expect(writesTo('/loops:freeze')).toHaveLength(1);
    });
    expect(writesTo('/loops:freeze')[0]?.body).toEqual({});
  });

  it('unfreezes', async () => {
    const user = userEvent.setup();
    await open(PATH);
    const s = within(await section());
    await s.findByText('No loops are frozen');
    await user.click(s.getByRole('button', { name: 'Freeze loops' }));
    await s.findByRole('button', { name: 'Unfreeze' });
    await user.click(s.getByRole('button', { name: 'Unfreeze' }));
    await waitFor(() => {
      expect(writesTo('/loops:unfreeze')).toHaveLength(1);
    });
    expect(await s.findByText('No loops are frozen')).toBeInTheDocument();
    expect(frozen()).toBe(0);
  });

  it('shows the step-up sign-in link when the server asks for a recent sign-in', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await open(PATH);
    const s = within(await section());
    await s.findByText('No loops are frozen');
    await user.click(s.getByRole('button', { name: 'Freeze loops' }));
    const alert = await s.findByRole('alert');
    expect(within(alert).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      '/auth/login?step_up=1&return=%2Fadmin%2Floops.freeze',
    );
    expect(frozen()).toBe(0);
  });
});
