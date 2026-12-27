import {
  render as renderView,
  screen,
  waitFor,
  within,
  type RenderOptions,
} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { BoardStoryProvider, storyOwner } from './board-story';
import { NewCompanyDialogView, type NewCompanyDialogViewProps } from './NewCompanyDialogView';

vi.mock('./NamedChip', () => ({
  NamedChip: ({ refId, title }: { refId: string; title?: string }) => <span>{title ?? refId}</span>,
}));

const stages = [
  { key: 'inbound', name: 'Inbound', kind: 'open' as const },
  { key: 'demo', name: 'Demo', kind: 'open' as const },
  { key: 'won', name: 'Won', kind: 'won' as const },
];
const viewer = { id: storyOwner.id, name: storyOwner.display_name };

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: BoardStoryProvider, ...options });
}

function renderDialog(props: Partial<NewCompanyDialogViewProps> = {}) {
  const onSubmit = vi.fn();
  const onClose = vi.fn();
  const onOpenExisting = vi.fn();
  render(
    <NewCompanyDialogView
      stages={stages}
      initialStage="inbound"
      viewer={viewer}
      onSubmit={onSubmit}
      onClose={onClose}
      onOpenExisting={onOpenExisting}
      {...props}
    />,
  );
  return { onSubmit, onClose, onOpenExisting };
}

const dialog = () => screen.getByRole('dialog', { name: 'New company' });

describe('New company dialog view', { timeout: 15_000 }, () => {
  it('is compact: a name, a website, the hint and the pills, with Cancel and Add company', () => {
    renderDialog();
    const d = within(dialog());
    expect(d.getByRole('textbox', { name: 'Company name' })).toHaveAttribute(
      'placeholder',
      'Company name',
    );
    expect(d.getByRole('textbox', { name: 'Website' })).toHaveAttribute(
      'placeholder',
      'Website, e.g. example.com',
    );
    expect(
      d.getByText(
        'Lands in Inbound. Web and product signals attach automatically once its domain is known.',
      ),
    ).toBeVisible();
    const pills = within(d.getByRole('group', { name: 'Company properties' }));
    expect(pills.getByRole('button', { name: 'Stage: Inbound' })).toBeVisible();
    expect(pills.getByRole('button', { name: 'Owner: Maya Lind' })).toBeVisible();
    expect(pills.getByRole('button', { name: 'Seats: not set' })).toBeVisible();
    expect(d.getByRole('button', { name: 'Cancel' })).toBeVisible();
    expect(d.getByRole('button', { name: 'Add company' })).toBeVisible();
  });

  it('focuses the name and submits on Enter with the stage and the viewer as owner', async () => {
    const user = userEvent.setup();
    const { onSubmit } = renderDialog();
    const name = within(dialog()).getByRole('textbox', { name: 'Company name' });
    await waitFor(() => {
      expect(name).toHaveFocus();
    });
    await user.type(name, 'Zephyr Labs{Enter}');
    expect(onSubmit).toHaveBeenCalledWith({
      name: 'Zephyr Labs',
      website: '',
      seats: '',
      stage: 'inbound',
      ownerId: storyOwner.id,
    });
  });

  it('starts in the given stage and says so in the hint', async () => {
    const user = userEvent.setup();
    const { onSubmit } = renderDialog({ initialStage: 'demo' });
    const d = within(dialog());
    expect(d.getByText(/^Lands in Demo\./)).toBeVisible();
    expect(d.getByRole('button', { name: 'Stage: Demo' })).toBeVisible();
    await user.type(d.getByRole('textbox', { name: 'Company name' }), 'Plover Systems');
    await user.click(d.getByRole('button', { name: 'Add company' }));
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({ stage: 'demo' }));
  });

  it('picks a stage from the Stage pill, and offers open stages only', async () => {
    const user = userEvent.setup();
    const { onSubmit } = renderDialog();
    const d = within(dialog());
    await user.click(d.getByRole('button', { name: 'Stage: Inbound' }));
    const list = await screen.findByRole('dialog', { name: 'Stage' });
    expect(within(list).queryByRole('option', { name: 'Won' })).toBeNull();
    await user.click(within(list).getByRole('option', { name: 'Demo' }));
    expect(await d.findByRole('button', { name: 'Stage: Demo' })).toBeVisible();
    expect(d.getByText(/^Lands in Demo\./)).toBeVisible();
    await user.type(d.getByRole('textbox', { name: 'Company name' }), 'Acme{Enter}');
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({ stage: 'demo' }));
  });

  it('keeps a visible focus indicator on the borderless fields', () => {
    renderDialog();
    const d = within(dialog());
    for (const name of ['Company name', 'Website']) {
      const field = d.getByRole('textbox', { name });
      expect(field).not.toHaveClass('outline-none');
      expect(field).toHaveClass('focus-visible:outline-2', 'focus-visible:outline-accent');
    }
  });

  it('can leave the owner unassigned', async () => {
    const user = userEvent.setup();
    const { onSubmit } = renderDialog();
    const d = within(dialog());
    await user.click(d.getByRole('button', { name: 'Owner: Maya Lind' }));
    const list = await screen.findByRole('dialog', { name: 'Owner' });
    await user.click(within(list).getByRole('option', { name: 'Unassigned' }));
    expect(await d.findByRole('button', { name: 'Owner: Owner' })).toBeVisible();
    await user.type(d.getByRole('textbox', { name: 'Company name' }), 'Acme{Enter}');
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({ ownerId: null }));
  });

  it('takes the seats count from its pill', async () => {
    const user = userEvent.setup();
    const { onSubmit } = renderDialog();
    const d = within(dialog());
    await user.click(d.getByRole('button', { name: 'Seats: not set' }));
    const pop = await screen.findByRole('dialog', { name: 'Seats' });
    await user.type(within(pop).getByRole('spinbutton', { name: 'Number of seats' }), '12');
    await user.keyboard('{Enter}');
    expect(await d.findByRole('button', { name: 'Seats: 12' })).toHaveTextContent('12 seats');
    expect(onSubmit).not.toHaveBeenCalled();
    await user.type(d.getByRole('textbox', { name: 'Company name' }), 'Acme{Enter}');
    expect(onSubmit).toHaveBeenCalledWith(expect.objectContaining({ seats: '12' }));
  });

  it('reports the website as it is typed', async () => {
    const user = userEvent.setup();
    const onWebsiteChange = vi.fn();
    renderDialog({ onWebsiteChange });
    await user.type(
      within(dialog()).getByRole('textbox', { name: 'Website' }),
      'zephyr-labs.example',
    );
    expect(onWebsiteChange).toHaveBeenLastCalledWith('zephyr-labs.example');
  });

  it('answers a known website with the company by name and an Open button', async () => {
    const user = userEvent.setup();
    const { onOpenExisting } = renderDialog({
      existing: { key: 'C-1', name: 'Kestrel Robotics' },
    });
    const note = within(screen.getByRole('status'));
    expect(note.getByText('Already in the CRM as')).toBeVisible();
    expect(note.getByText('Kestrel Robotics')).toBeVisible();
    await user.click(note.getByRole('button', { name: 'Open' }));
    expect(onOpenExisting).toHaveBeenCalledWith('C-1');
  });

  it('shows a problem and closes on Cancel without submitting', async () => {
    const user = userEvent.setup();
    const { onSubmit, onClose } = renderDialog({ problem: 'Add the company name.' });
    const d = within(dialog());
    expect(d.getByRole('alert')).toHaveTextContent('Add the company name.');
    await user.click(d.getByRole('button', { name: 'Cancel' }));
    expect(onClose).toHaveBeenCalled();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('disables Add company while the create is pending', () => {
    renderDialog({ pending: true });
    expect(within(dialog()).getByRole('button', { name: 'Add company' })).toBeDisabled();
  });

  it('shows the stage by name before the pipeline loads and disables its pill', () => {
    renderDialog({ stages: [], initialStage: 'inbound' });
    expect(within(dialog()).getByRole('button', { name: 'Stage: Inbound' })).toBeDisabled();
  });
});
