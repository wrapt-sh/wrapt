import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { MeetingDetail } from '../types';
import { ShareSection } from './ShareSection';

const share = vi.fn(() => Promise.resolve('ok'));
const unshare = vi.fn(() => Promise.resolve('ok'));
vi.mock('../hooks/useMeetingWrites', () => ({
  useMeetingWrites: () => ({ pending: false, notice: null, share, unshare }),
}));

interface P {
  id: string;
  slug: string;
  name: string;
  role: 'member';
  modules: { id: string; enabled: boolean }[];
}
const project = (slug: string, name: string, meetings = true): P => ({
  id: `id-${slug}`,
  slug,
  name,
  role: 'member',
  modules: [{ id: 'meetings', enabled: meetings }],
});
const state: { enabled: boolean; projects: P[]; current: P | undefined } = {
  enabled: true,
  projects: [],
  current: undefined,
};
vi.mock('@/shell/sdk', () => ({
  useProjects: () => ({ enabled: state.enabled, projects: state.projects }),
  useCurrentProject: () => state.current,
  ProjectChip: ({ name }: { slug: string; name: string }) => <span>{name}</span>,
}));

const chip = (slug: string, name: string) => ({ id: `id-${slug}`, slug, name });
const meeting = (over: Partial<MeetingDetail> = {}): MeetingDetail =>
  ({
    key: 'M-41',
    private: false,
    project: chip('halcyon', 'Halcyon'),
    capabilities: { owner: true, edit: true, regenerate: true, skip: true },
    ...over,
  }) as MeetingDetail;

const sharedWithFernhill = meeting({ shared_projects: [chip('fernhill', 'Fernhill')] });
const halcyon = project('halcyon', 'Halcyon');
const fernhill = project('fernhill', 'Fernhill');
const orchard = project('orchard', 'Orchard', false);

beforeEach(() => {
  share.mockClear();
  unshare.mockClear();
  state.enabled = true;
  state.projects = [halcyon, fernhill, orchard];
  state.current = halcyon;
});

describe('ShareSection (PJ4S)', () => {
  it('shows the home project and the shared projects by name', () => {
    render(<ShareSection meeting={sharedWithFernhill} />);
    expect(screen.getByText('Halcyon')).toBeInTheDocument();
    expect(screen.getByText('Home project')).toBeInTheDocument();
    const list = screen.getByRole('list', { name: 'Shared with' });
    expect(within(list).getByText('Fernhill')).toBeInTheDocument();
    expect(screen.getByText('+1')).toBeInTheDocument();
    expect(
      screen.getByText('Members of Fernhill can read this meeting. It stays in Halcyon.'),
    ).toBeInTheDocument();
    expect(screen.queryByText(/id-/)).not.toBeInTheDocument();
  });

  it('shares with a project from the Share menu', async () => {
    render(<ShareSection meeting={meeting()} />);
    await userEvent.setup().click(screen.getByRole('button', { name: 'Share' }));
    await userEvent.setup().click(await screen.findByRole('menuitem', { name: 'Fernhill' }));
    expect(share).toHaveBeenCalledWith('fernhill');
  });

  it('lists a project where Meetings is off as disabled and does not share with it', async () => {
    render(<ShareSection meeting={meeting()} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Share' }));
    const off = await screen.findByRole('menuitem', { name: /Orchard/ });
    expect(off).toHaveAttribute('aria-disabled', 'true');
    expect(within(off).getByText('Meetings is off')).toBeInTheDocument();
    await user.click(off);
    expect(share).not.toHaveBeenCalled();
  });

  it('opens the menu inline under the Project row and closes it with Escape, focus back on Share', async () => {
    render(<ShareSection meeting={meeting()} />);
    const user = userEvent.setup();
    const button = screen.getByRole('button', { name: 'Share' });
    expect(button).toHaveAttribute('aria-expanded', 'false');
    await user.click(button);
    const menu = screen.getByRole('menu', { name: 'Share with a project' });
    expect(button).toHaveAttribute('aria-expanded', 'true');
    // Inline in the rail's section, not in a portal.
    expect(menu.closest('section')).not.toBeNull();
    expect(screen.getByRole('menuitem', { name: 'Fernhill' })).toHaveFocus();
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(button).toHaveFocus();
  });

  it('closes the menu after a choice and on a click outside', async () => {
    render(<ShareSection meeting={meeting()} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Share' }));
    await user.click(screen.getByRole('menuitem', { name: 'Fernhill' }));
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Share' }));
    expect(screen.getByRole('menu')).toBeInTheDocument();
    await user.click(document.body);
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });

  it('does not offer the home project or one already shared', async () => {
    render(<ShareSection meeting={sharedWithFernhill} />);
    await userEvent.setup().click(screen.getByRole('button', { name: 'Share' }));
    expect(await screen.findByRole('menuitem', { name: /Orchard/ })).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Fernhill' })).not.toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Halcyon' })).not.toBeInTheDocument();
  });

  it('takes a share back with the x', async () => {
    render(<ShareSection meeting={sharedWithFernhill} />);
    const stop = screen.getByRole('button', { name: 'Stop sharing with Fernhill' });
    await userEvent.setup().click(stop);
    expect(unshare).toHaveBeenCalledWith('fernhill');
  });

  it('has no Share button for a restricted meeting, and says why', () => {
    render(<ShareSection meeting={meeting({ private: true })} />);
    expect(screen.queryByRole('button', { name: 'Share' })).not.toBeInTheDocument();
    expect(screen.getByText(/A restricted meeting is visible only to/)).toBeInTheDocument();
  });

  it('is read-only from a project that is not the home one', () => {
    state.current = fernhill;
    render(<ShareSection meeting={sharedWithFernhill} />);
    expect(screen.getByText('Shared with this project')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Share' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Stop sharing/ })).not.toBeInTheDocument();
  });

  it('gives a person who cannot edit the meeting no controls', () => {
    render(
      <ShareSection
        meeting={{
          ...sharedWithFernhill,
          capabilities: { owner: false, edit: false, regenerate: false, skip: false },
        }}
      />,
    );
    expect(screen.queryByRole('button', { name: 'Share' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Stop sharing/ })).not.toBeInTheDocument();
  });

  it('renders nothing while projects are off', () => {
    state.enabled = false;
    const { container } = render(<ShareSection meeting={meeting()} />);
    expect(container).toBeEmptyDOMElement();
  });
});
