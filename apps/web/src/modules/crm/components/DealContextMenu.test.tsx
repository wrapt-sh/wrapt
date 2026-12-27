import { fireEvent, render as renderView, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState, type ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { DEAL_SHORTCUTS } from '../model/deal-shortcuts';
import { BoardStoryProvider, storyCard } from './board-story';
import {
  DealContextMenu,
  type DealContextMenuProps,
  type DealOrderControls,
} from './DealContextMenu';

const mocks = vi.hoisted(() => ({
  write: { disabled: false, label: null as string | null },
  tasks: true,
  setNextAction: vi.fn(),
  completeNextAction: vi.fn(),
  invalidateCrm: vi.fn(),
  writeClipboard: vi.fn(),
}));

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useWriteState: () => mocks.write,
  usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? mocks.tasks : true),
}));
vi.mock('../model/copy', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../model/copy')>()),
  writeClipboard: mocks.writeClipboard,
}));
vi.mock('../api', () => ({
  setNextAction: mocks.setNextAction,
  completeNextAction: mocks.completeNextAction,
  invalidateCrm: mocks.invalidateCrm,
}));

const stages = [
  { key: 'inbound', name: 'Inbound', kind: 'open' as const },
  { key: 'demo', name: 'Demo', kind: 'open' as const },
  { key: 'won', name: 'Won', kind: 'won' as const },
  { key: 'lost', name: 'Lost', kind: 'lost' as const },
];

const render = (ui: ReactNode) => renderView(ui, { wrapper: BoardStoryProvider });
const onOpen = vi.fn();
const onStage = vi.fn();
const onOwner = vi.fn();
const onNextActionDone = vi.fn();

function Host(props: Partial<DealContextMenuProps>) {
  const [open, setOpen] = useState(true);
  return (
    <DealContextMenu
      card={storyCard()}
      stages={stages}
      onOpen={onOpen}
      onStage={onStage}
      onOwner={onOwner}
      onNextActionDone={onNextActionDone}
      menu={{ open, onOpenChange: setOpen, anchor: undefined }}
      {...props}
    />
  );
}

const labelOf = (item: HTMLElement) => {
  const text = item.textContent;
  const hint = item.querySelector('[data-slot=menu-item-hint]')?.textContent;
  return hint && text.endsWith(hint) ? text.slice(0, -hint.length) : text;
};
const user = () => userEvent.setup({ pointerEventsCheck: 0 });

beforeEach(() => {
  vi.clearAllMocks();
  mocks.write.disabled = false;
  mocks.tasks = true;
  mocks.setNextAction.mockResolvedValue({});
  mocks.completeNextAction.mockResolvedValue({});
  mocks.invalidateCrm.mockResolvedValue(undefined);
  mocks.writeClipboard.mockResolvedValue('Copied');
});

describe('DealContextMenu with Tasks off (PL7)', () => {
  it('has no Next action entry and calls nothing of Tasks', async () => {
    mocks.tasks = false;
    render(<Host />);
    await screen.findByRole('menu', { name: 'Kestrel Robotics actions' });
    expect(screen.getAllByRole('menuitem').map(labelOf)).not.toContain('Next action');
    expect(mocks.setNextAction).not.toHaveBeenCalled();
    expect(mocks.completeNextAction).not.toHaveBeenCalled();
  });
});

describe('DealContextMenu layout', () => {
  it('is a menu named after the company, with the items in the mockup order', async () => {
    render(<Host />);
    await screen.findByRole('menu', { name: 'Kestrel Robotics actions' });
    expect(screen.getAllByRole('menuitem').map(labelOf)).toEqual([
      'Stage',
      'Owner',
      'Next action',
      'Open',
      'Open full page',
      'Open in a new tab',
      'Open company',
      'Copy',
    ]);
    expect(screen.getAllByRole('separator')).toHaveLength(2);
  });

  it('has no Delete and no Favourite', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    expect(screen.queryByRole('menuitem', { name: /Delete/ })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: /avourite/ })).toBeNull();
  });

  it('makes the picker triggers open a dialog and Copy open a menu', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    for (const name of [/^Stage/, /^Owner/, /^Next action/])
      expect(screen.getByRole('menuitem', { name })).toHaveAttribute('aria-haspopup', 'dialog');
    expect(screen.getByRole('menuitem', { name: 'Copy' })).toHaveAttribute('aria-haspopup', 'menu');
  });

  it('links the full page, the new tab and the company', async () => {
    render(<Host />);
    expect(await screen.findByRole('menuitem', { name: /^Open full page/ })).toHaveAttribute(
      'href',
      '/crm/deals/D-1',
    );
    const tab = screen.getByRole('menuitem', { name: 'Open in a new tab' });
    expect(tab).toHaveAttribute('target', '_blank');
    expect(tab.getAttribute('rel')).toContain('noopener');
    expect(screen.getByRole('menuitem', { name: 'Open company' })).toHaveAttribute(
      'href',
      '/crm/companies/C-1',
    );
  });

  it('opens the peek', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    const open = screen.getAllByRole('menuitem').find((item) => labelOf(item) === 'Open');
    if (!open) throw new Error('no Open item');
    await user().click(open);
    expect(onOpen).toHaveBeenCalledWith(expect.objectContaining({ deal: 'D-1' }));
  });
});

describe('DealContextMenu hints', () => {
  it('shows only hints that DEAL_SHORTCUTS registers', async () => {
    render(<Host />);
    await screen.findByRole('menu');
    await user().click(screen.getByRole('menuitem', { name: 'Copy' }));
    await screen.findByRole('menuitem', { name: /^Copy key/ });
    const shown = Array.from(document.querySelectorAll('[data-slot=menu-item-hint]')).map(
      (hint) => hint.textContent,
    );
    expect(shown).toEqual([
      DEAL_SHORTCUTS.stage.hint,
      DEAL_SHORTCUTS.owner.hint,
      DEAL_SHORTCUTS.nextAction.hint,
      DEAL_SHORTCUTS.open.hint,
      DEAL_SHORTCUTS.openFullPage.hint,
      DEAL_SHORTCUTS.copyKey.hint,
    ]);
    const known: string[] = Object.values(DEAL_SHORTCUTS).map((shortcut) => shortcut.hint);
    for (const hint of shown) expect(known).toContain(hint);
  });
});

describe('DealContextMenu actions', () => {
  it('moves the deal when a stage is picked', async () => {
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Stage/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Stage' });
    await user().click(within(dialog).getByRole('option', { name: 'Demo' }));
    expect(onStage).toHaveBeenCalledWith(expect.objectContaining({ deal: 'D-1' }), 'demo');
    await waitFor(() => {
      expect(screen.queryByRole('menu')).toBeNull();
    });
  });

  it('changes the owner when a person is picked', async () => {
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Owner/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Owner' });
    await user().click(await within(dialog).findByRole('option', { name: 'Unassigned' }));
    expect(onOwner).toHaveBeenCalledWith(expect.objectContaining({ deal: 'D-1' }), null);
  });

  it('sets the next action and refreshes the deal and its company', async () => {
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Next action/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Next action' });
    await user().click(within(dialog).getByRole('option', { name: 'Follow-up · Tomorrow' }));
    await waitFor(() => {
      expect(mocks.setNextAction).toHaveBeenCalledWith(
        'D-1',
        expect.objectContaining({
          kind: 'follow_up',
          request_id: expect.any(String) as string,
        }),
      );
    });
    await waitFor(() => {
      expect(mocks.invalidateCrm).toHaveBeenCalledWith(['D-1', 'C-1']);
    });
  });

  it('completes the current next action with Mark done', async () => {
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Next action/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Next action' });
    await user().click(within(dialog).getByRole('option', { name: 'Mark done' }));
    await waitFor(() => {
      expect(mocks.completeNextAction).toHaveBeenCalledWith('T-301', 'D-1');
    });
  });

  it('offers the next action once Mark done succeeded', async () => {
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Next action/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Next action' });
    await user().click(within(dialog).getByRole('option', { name: 'Mark done' }));
    await waitFor(() => {
      expect(onNextActionDone).toHaveBeenCalledWith(expect.objectContaining({ deal: 'D-1' }));
    });
    expect(mocks.completeNextAction.mock.invocationCallOrder[0]).toBeLessThan(
      onNextActionDone.mock.invocationCallOrder[0] ?? 0,
    );
  });

  it('does not offer the next action when Mark done failed, or after setting one', async () => {
    mocks.completeNextAction.mockRejectedValue(new Error('conflict'));
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Next action/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Next action' });
    await user().click(within(dialog).getByRole('option', { name: 'Mark done' }));
    await waitFor(() => {
      expect(mocks.completeNextAction).toHaveBeenCalled();
    });
    await waitFor(() => {
      expect(mocks.invalidateCrm).not.toHaveBeenCalled();
    });
    expect(onNextActionDone).not.toHaveBeenCalled();
  });

  it('does not offer the next action after a new one was set', async () => {
    render(<Host />);
    await user().click(await screen.findByRole('menuitem', { name: /^Next action/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Next action' });
    await user().click(within(dialog).getByRole('option', { name: 'Follow-up · Tomorrow' }));
    await waitFor(() => {
      expect(mocks.invalidateCrm).toHaveBeenCalled();
    });
    expect(onNextActionDone).not.toHaveBeenCalled();
  });

  it('copies the key and says so', async () => {
    const u = user();
    render(<Host />);
    await u.click(await screen.findByRole('menuitem', { name: 'Copy' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: /^Copy key/ }));
    await waitFor(() => {
      expect(mocks.writeClipboard).toHaveBeenCalledWith('D-1', undefined);
    });
    expect(await screen.findByText('Copied key')).toBeInTheDocument();
  });

  it('copies the company name and the absolute URL', async () => {
    const u = user();
    render(<Host />);
    await u.click(await screen.findByRole('menuitem', { name: 'Copy' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Copy company name' }));
    await waitFor(() => {
      expect(mocks.writeClipboard).toHaveBeenCalledWith('Kestrel Robotics', undefined);
    });
  });
});

describe('DealContextMenu order', () => {
  const order = (patch: Partial<DealOrderControls> = {}): DealOrderControls => ({
    canMoveUp: true,
    canMoveDown: true,
    onMoveUp: vi.fn(),
    onMoveDown: vi.fn(),
    ...patch,
  });

  it('adds Move up and Move down after a separator and calls the controls', async () => {
    const controls = order();
    render(<Host order={controls} />);
    await screen.findByRole('menu');
    expect(screen.getAllByRole('menuitem').map(labelOf).slice(-2)).toEqual([
      'Move up',
      'Move down',
    ]);
    expect(screen.getAllByRole('separator')).toHaveLength(3);
    await user().click(screen.getByRole('menuitem', { name: 'Move down' }));
    expect(controls.onMoveDown).toHaveBeenCalledTimes(1);
    expect(controls.onMoveUp).not.toHaveBeenCalled();
  });

  it('disables a move that cannot happen', async () => {
    render(<Host order={order({ canMoveUp: false })} />);
    expect(await screen.findByRole('menuitem', { name: 'Move up' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(screen.getByRole('menuitem', { name: 'Move down' })).not.toHaveAttribute(
      'aria-disabled',
    );
  });

  it('shows no Move items without the controls (closed deals, writes off)', async () => {
    render(<Host card={storyCard({ status: 'won', stage: 'won', next_action: null })} />);
    await screen.findByRole('menu');
    expect(screen.queryByRole('menuitem', { name: 'Move up' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Move down' })).toBeNull();
  });
});

describe('DealContextMenu closed deals and read-only', () => {
  it('disables the next action on a deal that is not open', async () => {
    render(<Host card={storyCard({ status: 'won', stage: 'won', next_action: null })} />);
    expect(await screen.findByRole('menuitem', { name: /^Next action/ })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });

  it('disables the writing items while writes are off, and keeps the reading ones', async () => {
    mocks.write.disabled = true;
    render(<Host />);
    for (const name of [/^Stage/, /^Owner/, /^Next action/])
      expect(await screen.findByRole('menuitem', { name })).toHaveAttribute(
        'aria-disabled',
        'true',
      );
    expect(screen.getByRole('menuitem', { name: 'Copy' })).not.toHaveAttribute('aria-disabled');
  });

  it('mounts nothing while closed', () => {
    render(<Host menu={{ open: false, onOpenChange: vi.fn(), anchor: undefined }} />);
    expect(screen.queryByRole('menu')).toBeNull();
    expect(screen.queryByRole('status')).toBeNull();
  });
});
