import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import simulatedUserEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { applyThemePreference } from '../theme';
import { Kanban } from './kanban';

function renderBoard(disabled = false, reorder = true) {
  const onMove = vi.fn();
  render(
    <Kanban
      columns={[
        { id: 'todo', label: 'To do', items: [{ id: 'T-1' }] },
        { id: 'done', label: 'Done', items: [] },
      ]}
      disabled={disabled}
      canReorder={() => reorder}
      onMove={onMove}
      itemLabel={(id) => id}
      columnLabel={(id) => (id === 'done' ? 'Done' : 'To do')}
      renderItem={() => <button type="button">Prepare the demo</button>}
    />,
  );
  const source = screen.getByRole('button', { name: 'Prepare the demo' });
  const target = screen.getByRole('region', { name: 'Done' });
  const a = source.getBoundingClientRect();
  const b = target.getBoundingClientRect();
  return {
    onMove,
    source,
    target,
    start: { clientX: a.left + a.width / 2, clientY: a.top + a.height / 2 },
    end: { clientX: b.left + b.width / 2, clientY: b.top + 70 },
  };
}

function expectCardUnderPointer(column: HTMLElement, point: { clientX: number; clientY: number }) {
  const box = column.getBoundingClientRect();
  const copies = screen
    .getAllByText('Prepare the demo')
    .map((node) => node.parentElement)
    .filter((node): node is HTMLElement => node instanceof HTMLElement)
    .filter((node) => {
      const r = node.getBoundingClientRect();
      return (
        Number(getComputedStyle(node).opacity) > 0.5 &&
        r.left <= point.clientX &&
        point.clientX <= r.right &&
        r.top <= point.clientY &&
        point.clientY <= r.bottom &&
        point.clientX >= box.left &&
        point.clientX <= box.right &&
        point.clientY >= box.top &&
        point.clientY <= box.bottom
      );
    });
  expect(copies).toHaveLength(1);
}

function touchEvent(
  target: HTMLElement,
  type: 'touchstart' | 'touchmove' | 'touchend',
  coords: { clientX: number; clientY: number },
) {
  const touch = new Touch({
    identifier: 1,
    target,
    ...coords,
    pageX: coords.clientX + window.scrollX,
    pageY: coords.clientY + window.scrollY,
  });
  return fireEvent(
    target,
    new TouchEvent(type, {
      bubbles: true,
      cancelable: true,
      touches: type === 'touchend' ? [] : [touch],
      targetTouches: type === 'touchend' ? [] : [touch],
      changedTouches: [touch],
    }),
  );
}

describe.each(['light', 'dark'] as const)('Kanban pointer surface in %s', (theme) => {
  it.each([
    { disabled: false, reorder: true },
    { disabled: false, reorder: false },
    { disabled: true, reorder: false },
  ])('lets a quick 40 px touch swipe scroll without a drag with %o', ({ disabled, reorder }) => {
    applyThemePreference(theme, { persist: false });
    const { source, onMove, start } = renderBoard(disabled, reorder);
    const card = source.closest('[data-slot="kanban-card"]');
    if (!(card instanceof HTMLElement)) throw new Error('Missing card');
    touchEvent(source, 'touchstart', start);
    expect(touchEvent(source, 'touchmove', { ...start, clientX: start.clientX + 40 })).toBe(true);
    expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
    expect(card).not.toHaveClass('opacity-40');
    touchEvent(source, 'touchend', { ...start, clientX: start.clientX + 40 });
    expect(onMove).not.toHaveBeenCalled();
    expect(getComputedStyle(card).touchAction).not.toBe('none');
  });

  it('starts a mouse drag after 4 px and moves to another column', async () => {
    applyThemePreference(theme, { persist: false });
    const { source, target, onMove, start, end } = renderBoard();
    const simulated = simulatedUserEvent.setup();
    await simulated.pointer({ target: source, keys: '[MouseLeft>]', coords: start });
    await simulated.pointer({ target: source, coords: { ...start, clientX: start.clientX + 2 } });
    expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
    await simulated.pointer({ target: source, coords: { ...start, clientX: start.clientX + 8 } });
    await waitFor(() =>
      expect(document.querySelector('[aria-live="assertive"]')).toHaveTextContent('Picked up T-1'),
    );
    await simulated.pointer({ target, coords: end });
    await waitFor(() =>
      expect(document.querySelector('[aria-live="assertive"]')).toHaveTextContent('is over Done'),
    );
    // A visible copy of the card sits under the pointer, inside the target column.
    expectCardUnderPointer(target, end);
    // The copy is inert: Tab cannot move focus into it.
    expect(document.querySelector('[data-slot="kanban-card-overlay"]')).toHaveAttribute('inert');
    await simulated.pointer({ target, keys: '[/MouseLeft]', coords: end });
    expect(onMove).toHaveBeenCalledExactlyOnceWith({
      itemId: 'T-1',
      from: 'todo',
      to: 'done',
      beforeId: null,
      afterId: null,
    });
  });

  it('returns the card to its column when the drag is cancelled with Escape', async () => {
    applyThemePreference(theme, { persist: false });
    const { source, target, onMove, start, end } = renderBoard();
    const simulated = simulatedUserEvent.setup();
    await simulated.pointer({ target: source, keys: '[MouseLeft>]', coords: start });
    await simulated.pointer({ target: source, coords: { ...start, clientX: start.clientX + 8 } });
    await simulated.pointer({ target, coords: end });
    await waitFor(() => {
      expectCardUnderPointer(target, end);
    });
    await simulated.keyboard('{Escape}');
    await waitFor(() => {
      expect(document.querySelector('[data-slot="kanban-card-overlay"]')).toBeNull();
    });
    await simulated.pointer({ target, keys: '[/MouseLeft]', coords: end });
    expect(onMove).not.toHaveBeenCalled();
    const card = source.closest('[data-slot="kanban-card"]');
    expect(card).not.toHaveClass('opacity-40');
  });

  it('moves a card after a touch press held for 250 ms', async () => {
    applyThemePreference(theme, { persist: false });
    const { source, onMove, start, end } = renderBoard();
    touchEvent(source, 'touchstart', start);
    expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
    await waitFor(() =>
      expect(document.querySelector('[aria-live="assertive"]')).toHaveTextContent('Picked up T-1'),
    );
    touchEvent(source, 'touchmove', end);
    await waitFor(() =>
      expect(document.querySelector('[aria-live="assertive"]')).toHaveTextContent('is over Done'),
    );
    touchEvent(source, 'touchend', end);
    expect(onMove).toHaveBeenCalledExactlyOnceWith({
      itemId: 'T-1',
      from: 'todo',
      to: 'done',
      beforeId: null,
      afterId: null,
    });
  });

  it('hides the menu at rest, reveals it on real hover and focus, and keeps it in the tab order', async () => {
    applyThemePreference(theme, { persist: false });
    await page.viewport(960, 600);
    render(
      <Kanban
        columns={[{ id: 'todo', label: 'To do', items: [{ id: 'T-1' }] }]}
        canReorder={() => true}
        onMove={vi.fn()}
        itemLabel={(id) => id}
        columnLabel={() => 'To do'}
        renderItem={() => <button type="button">Prepare the demo</button>}
      />,
    );
    const source = screen.getByRole('button', { name: 'Prepare the demo' });
    const trigger = screen.getByRole('button', { name: 'Actions for T-1' });
    await userEvent.hover(document.body, { position: { x: 900, y: 500 } });
    expect(getComputedStyle(trigger).opacity).toBe('0');
    await userEvent.hover(source);
    expect(getComputedStyle(trigger).opacity).toBe('1');
    await userEvent.unhover(source);
    source.focus();
    expect(getComputedStyle(trigger).opacity).toBe('1');
    // The hidden trigger is a native tab stop rather than display:none or aria-hidden.
    await userEvent.tab({ shift: true });
    expect(trigger).toHaveFocus();
    expect(trigger).not.toHaveAttribute('aria-hidden');
  });

  it('preserves editor and data-no-drag gestures instead of activating the pointer sensor', async () => {
    applyThemePreference(theme, { persist: false });
    const onMove = vi.fn();
    render(
      <Kanban
        columns={[{ id: 'todo', label: 'To do', items: [{ id: 'T-1' }] }]}
        canReorder={() => true}
        onMove={onMove}
        itemLabel={(id) => id}
        columnLabel={() => 'To do'}
        renderItem={() => (
          <>
            <input aria-label="Title" defaultValue="A draft" />
            <button type="button" data-no-drag>
              Keep gesture
            </button>
          </>
        )}
      />,
    );
    const simulated = simulatedUserEvent.setup();
    for (const target of [
      screen.getByRole('textbox', { name: 'Title' }),
      screen.getByRole('button', { name: 'Keep gesture' }),
    ]) {
      const rect = target.getBoundingClientRect();
      await simulated.pointer({
        target,
        keys: '[MouseLeft>]',
        coords: { clientX: rect.left + 5, clientY: rect.top + 5 },
      });
      await simulated.pointer({
        target,
        coords: { clientX: rect.left + 30, clientY: rect.top + 5 },
      });
      expect(document.querySelector('[aria-live="assertive"]')).not.toHaveTextContent('Picked up');
      await simulated.pointer({ keys: '[/MouseLeft]' });
    }
    expect(onMove).not.toHaveBeenCalled();
  });
});
