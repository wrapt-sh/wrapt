import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { ArchivedBanner, ModuleOff, NoAccess } from './states';

describe('NoAccess', () => {
  it('says so without naming anyone or anything inside the project', async () => {
    render(<NoAccess projectName="Fernhill" goTo={{ name: 'Default', onGo: vi.fn() }} />);
    expect(
      screen.getByRole('heading', { name: 'You don’t have access to this project' }),
    ).toBeInTheDocument();
    expect(screen.getByText(/You are not a member of Fernhill/)).toBeInTheDocument();
    expect(screen.getByText(/Ask a workspace admin to add you/)).toBeInTheDocument();
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('goes to the first project', async () => {
    const onGo = vi.fn();
    render(<NoAccess projectName="Fernhill" goTo={{ name: 'Default', onGo }} />);
    await userEvent.click(screen.getByRole('button', { name: 'Go to Default' }));
    expect(onGo).toHaveBeenCalledOnce();
  });

  it('has no button when there is nowhere to go', () => {
    render(<NoAccess projectName="Fernhill" />);
    expect(screen.queryByRole('button')).toBeNull();
  });
});

describe('ModuleOff', () => {
  it('offers a project admin to turn the module on', async () => {
    const onTurnOn = vi.fn();
    render(
      <ModuleOff moduleLabel="Meetings" projectName="Halcyon" canTurnOn onTurnOn={onTurnOn} />,
    );
    expect(screen.getByRole('heading', { name: 'Meetings is off in Halcyon' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Turn on Meetings' }));
    expect(onTurnOn).toHaveBeenCalledOnce();
  });

  it('tells a member to ask a project admin', () => {
    render(<ModuleOff moduleLabel="Meetings" projectName="Halcyon" canTurnOn={false} />);
    expect(screen.queryByRole('button', { name: /Turn on/ })).toBeNull();
    expect(screen.getByText('Ask a project admin to turn it on.')).toBeInTheDocument();
  });

  it('disables the button while the call runs', () => {
    render(<ModuleOff moduleLabel="Meetings" projectName="Halcyon" canTurnOn pending />);
    expect(screen.getByRole('button', { name: 'Turn on Meetings' })).toBeDisabled();
  });
});

describe('ArchivedBanner', () => {
  it('explains read-only', () => {
    render(<ArchivedBanner projectName="Orchard" />);
    expect(screen.getByRole('status')).toHaveTextContent(
      'Orchard is archived and read-only. Its data is kept; a workspace admin can restore it under Admin → Projects.',
    );
  });

  it('uses the threads copy', () => {
    render(<ArchivedBanner projectName="Orchard" variant="threads" />);
    expect(screen.getByRole('status')).toHaveTextContent(
      'Orchard is archived. Threads already started keep working; new threads cannot be started here.',
    );
  });
});
