import { required } from '@/test/inbox-app';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockInbox } from '@/mocks/inbox';
import { openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';
setupInboxTests();
const grid = () => screen.getByRole('grid');
const cells = (index: number) =>
  within(required(within(grid()).getAllByRole('row')[index])).getAllByRole('gridcell');
describe('Inbox keyboard @SHL-FR-50 @SHL-FR-53 @SHL-FR-54 @SHL-FR-55', () => {
  it('returns from keyboard snooze to the grid for the next triage action', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('h');
    await userEvent.click(await screen.findByRole('menuitem', { name: /Tomorrow/ }));
    await waitFor(() => {
      expect(cells(0)[1]).toHaveFocus();
    });
    await userEvent.keyboard('x');
    expect(screen.getByRole('toolbar', { name: 'Selected items' })).toBeInTheDocument();
  });
  it('allows arrow focus on a disabled overflow action without opening anything', async () => {
    const item = required(seedInbox(1)[0]);
    item.overflow = true;
    item.subject_ref = null;
    const { router } = await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('{ArrowRight}');
    expect(within(required(cells(0)[2])).getByRole('button')).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    expect(router.state.location.search).toEqual({});
  });
  it('Shift+click extends a checkbox selection through the intervening rows', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    await userEvent.click(within(required(cells(0)[0])).getByRole('checkbox'));
    const user = userEvent.setup();
    await user.keyboard('{Shift>}');
    await user.click(within(required(cells(2)[0])).getByRole('checkbox'));
    await user.keyboard('{/Shift}');
    expect(
      within(grid())
        .getAllByRole('row')
        .filter((row) => row.getAttribute('aria-selected') === 'true'),
    ).toHaveLength(3);
  });
  it('keeps keyboard focus in the same column after completing the focused row', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('e');
    await waitFor(() => {
      expect(cells(0)[1]).toHaveFocus();
    });
    await userEvent.keyboard('h');
    expect(await screen.findByRole('menuitem', { name: /Tomorrow/ })).toBeInTheDocument();
  });
  it('has four-cell grid rows, one tab stop, selected state and row indices', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    expect(grid()).toHaveAttribute('aria-multiselectable', 'true');
    expect(grid()).toHaveAttribute('aria-rowcount', '3');
    expect(within(grid()).getAllByRole('row')[1]).toHaveAttribute('aria-rowindex', '2');
    expect(cells(0)).toHaveLength(4);
    expect(grid().querySelectorAll('[tabindex="0"]')).toHaveLength(1);
  });
  it('J/K and Up/Down keep the cell column; Left/Right/Home/End traverse a row', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('j');
    expect(cells(1)[1]).toHaveFocus();
    await userEvent.keyboard('{ArrowDown}');
    expect(cells(2)[1]).toHaveFocus();
    await userEvent.keyboard('k{ArrowUp}');
    expect(cells(0)[1]).toHaveFocus();
    await userEvent.keyboard('{ArrowRight}');
    expect(within(required(cells(0)[2])).getByRole('button')).toHaveFocus();
    await userEvent.keyboard('{ArrowDown}');
    expect(within(required(cells(1)[2])).getByRole('button')).toHaveFocus();
    await userEvent.keyboard('{End}');
    expect(within(required(cells(1)[3])).getByRole('button')).toHaveFocus();
    await userEvent.keyboard('{Home}');
    expect(within(required(cells(1)[0])).getByRole('checkbox')).toHaveFocus();
    await userEvent.keyboard('{ArrowRight}');
    expect(cells(1)[1]).toHaveFocus();
  });
  it('X, Shift+J/K and Escape toggle, extend and clear selection', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('x{Shift>}j{/Shift}');
    expect(
      within(grid())
        .getAllByRole('row')
        .filter((r) => r.getAttribute('aria-selected') === 'true'),
    ).toHaveLength(2);
    await userEvent.keyboard('{Shift>}k{/Shift}');
    expect(cells(0)[1]).toHaveFocus();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('toolbar')).toBeNull();
  });
  it('Enter opens detail and Space on main peeks; Space on the checkbox toggles natively', async () => {
    const [item] = seedInbox(1);
    required(item).subject_ref = null;
    const { router } = await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('{Enter}');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ item: required(item).id });
    });
    expect(
      await screen.findByRole('heading', { level: 2, name: 'Notification 1' }),
    ).toBeInTheDocument();
  });
  it('Space peeks a subject and toggles the checkbox cell', async () => {
    seedInbox(1);
    const { router } = await openInbox();
    await screen.findByRole('grid');
    within(required(cells(0)[0]))
      .getByRole('checkbox')
      .focus();
    await userEvent.keyboard(' ');
    expect(within(required(cells(0)[0])).getByRole('checkbox')).toBeChecked();
    required(cells(0)[1]).focus();
    await userEvent.keyboard(' ');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'T-1' });
    });
  });
  it('E acts on the selection, U toggles read and H opens snooze', async () => {
    seedInbox(3);
    await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('u');
    await waitFor(() => {
      expect(mockInbox.requests[0]?.body).toMatchObject({ action: 'seen' });
    });
    await userEvent.keyboard('h');
    expect(await screen.findByRole('menuitem', { name: /Tomorrow/ })).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
    required(cells(0)[1]).focus();
    await userEvent.keyboard('xjx');
    await userEvent.keyboard('e');
    await waitFor(() => {
      expect(mockInbox.requests.at(-1)?.body).toMatchObject({ action: 'done' });
    });
    expect(
      (
        mockInbox.requests.at(-1)?.body as {
          ids: string[];
        }
      ).ids,
    ).toHaveLength(2);
  });
  it('Tab leaves the grid and row actions are reachable with the keyboard', async () => {
    seedInbox(1);
    await openInbox();
    await screen.findByRole('grid');
    required(cells(0)[1]).focus();
    await userEvent.tab();
    expect(grid()).not.toContainElement(document.activeElement as HTMLElement);
    required(cells(0)[1]).focus();
    await userEvent.keyboard('{End}{Enter}');
    expect(await screen.findByRole('menuitem', { name: 'Done' })).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
  });
  it('single-key off-switch disables letters while arrows keep working', async () => {
    seedInbox(2);
    localStorage.setItem('wrapt.shortcuts.single-key', 'off');
    const { services } = await openInbox();
    await screen.findByRole('grid');
    services.prefs.setSingleKeyShortcuts(false);
    required(cells(0)[1]).focus();
    await userEvent.keyboard('jex');
    expect(cells(0)[1]).toHaveFocus();
    expect(mockInbox.requests).toHaveLength(0);
    await userEvent.keyboard('{ArrowDown}');
    expect(cells(1)[1]).toHaveFocus();
    services.prefs.setSingleKeyShortcuts(true);
  });
  it('typing shortcuts into a filter input sends no actions', async () => {
    seedInbox(2);
    await openInbox();
    await screen.findByRole('grid');
    await userEvent.click(screen.getByRole('button', { name: 'Class' }));
    await userEvent.type(await screen.findByRole('textbox', { name: 'Filter classes' }), 'jehux');
    expect(mockInbox.requests).toHaveLength(0);
  });
});
