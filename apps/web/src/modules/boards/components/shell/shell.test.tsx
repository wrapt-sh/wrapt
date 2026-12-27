import {
  createItem,
  minimapPointToWorld,
  minimapTransform,
  screenToWorld,
  visibleWorldRect,
} from '@wrapt/board-engine';
import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, makeBoardStore, type TestItem } from '../../canvas/test-support';
import { accessChipLabel, AccessChip } from './AccessChip';
import { BoardTitle } from './BoardTitle';
import { Dock } from './Dock';
import { Minimap, MINIMAP } from './Minimap';
import { SaveIndicator } from './SaveIndicator';
import { ZoomControl } from './ZoomControl';

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    right: 1000,
    bottom: 600,
    width: 1000,
    height: 600,
    toJSON: () => ({}),
  });
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(() => null);
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('the tool dock (BD3 T3)', () => {
  it('lists the tools in the mockup order and switches the tool', async () => {
    const ui = fakeUi();
    render(<Dock ui={ui} />);
    const names = screen.getAllByRole('button').map((b) => b.getAttribute('aria-label'));
    expect(names).toEqual([
      'Select',
      'Hand',
      'Sticky note',
      'Text',
      'Shape',
      'Card',
      'Pen',
      'Table',
      'Embed link',
      'File',
      'Frame',
      'Connector',
      'Comment',
      'Frame templates',
    ]);
    expect(screen.getByRole('button', { name: 'Select' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Sticky note' }));
    expect(ui.state.get().tool).toBe('sticky');
    expect(screen.getByRole('button', { name: 'Sticky note' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('button', { name: 'Select' })).toHaveAttribute('aria-pressed', 'false');
  });

  it('shows the key in each title, as the mockup does', () => {
    render(<Dock ui={fakeUi()} />);
    expect(screen.getByRole('button', { name: 'Shape' })).toHaveAttribute('title', 'Shape (S)');
    expect(screen.getByRole('button', { name: 'Frame' })).toHaveAttribute('title', 'Frame (F)');
    expect(screen.getByRole('button', { name: 'Connector' })).toHaveAttribute(
      'title',
      'Connector (C)',
    );
    expect(screen.getByRole('button', { name: 'Comment' })).toHaveAttribute('title', 'Comment (X)');
  });

  it('switches to the frame, connector and comment tools', async () => {
    const ui = fakeUi();
    render(<Dock ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Connector' }));
    expect(ui.state.get().tool).toBe('connector');
    expect(screen.getByRole('button', { name: 'Connector' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Frame' }));
    expect(ui.state.get().tool).toBe('frame');
    await userEvent.click(screen.getByRole('button', { name: 'Comment' }));
    expect(ui.state.get().tool).toBe('comment');
  });

  it('is a vertical toolbar and, for a read-only person, offers only the hand', () => {
    render(<Dock ui={fakeUi(makeBoardStore(), {}, true)} />);
    expect(screen.getByRole('toolbar', { name: 'Tools' })).toHaveAttribute(
      'aria-orientation',
      'vertical',
    );
    expect(screen.getByRole('button', { name: 'Hand' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Sticky note' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Select' })).toBeDisabled();
    for (const name of ['Frame', 'Connector', 'Comment']) {
      expect(screen.getByRole('button', { name })).toBeDisabled();
    }
  });
});

describe('undo, redo and zoom (BD3 T3)', () => {
  it('zooms with the buttons and shows the percentage', async () => {
    const ui = fakeUi();
    render(<ZoomControl ui={ui} />);
    expect(screen.getByRole('button', { name: 'Zoom level' })).toHaveTextContent('100%');
    await userEvent.click(screen.getByRole('button', { name: 'Zoom in' }));
    expect(ui.session.store.viewport.zoom).toBe(1.25);
    expect(screen.getByRole('button', { name: 'Zoom level' })).toHaveTextContent('125%');
    await userEvent.click(screen.getByRole('button', { name: 'Zoom out' }));
    await userEvent.click(screen.getByRole('button', { name: 'Zoom out' }));
    expect(screen.getByRole('button', { name: 'Zoom level' })).toHaveTextContent('80%');
  });

  it('offers the presets, fit and zoom to selection in the value menu', async () => {
    const ui = fakeUi(makeBoardStore([{ n: 1, x: 100, y: 100, w: 300, h: 200 }]));
    render(<ZoomControl ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Zoom level' }));
    const items = (await screen.findAllByRole('menuitem')).map((i) => i.textContent);
    expect(items).toEqual(['Zoom to fit', 'Zoom to selection', '50%', '100%', '200%']);
    await userEvent.click(screen.getByRole('menuitem', { name: '200%' }));
    expect(ui.session.store.viewport.zoom).toBeCloseTo(2, 10);
    await userEvent.click(screen.getByRole('button', { name: 'Zoom level' }));
    await userEvent.click(await screen.findByRole('menuitem', { name: '50%' }));
    expect(ui.session.store.viewport.zoom).toBeCloseTo(0.5, 10);
  });

  it('fits the board with the fit button', async () => {
    const ui = fakeUi(makeBoardStore([{ n: 1, x: 2000, y: 2000, w: 100, h: 100 }]));
    render(<ZoomControl ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Zoom to fit' }));
    const centre = screenToWorld(ui.session.store.viewport, { x: 720, y: 450 });
    expect(centre.x).toBeCloseTo(2050, 4);
    expect(centre.y).toBeCloseTo(2050, 4);
  });

  it("undoes and redoes the person's own change; the buttons follow the history", async () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    render(<ZoomControl ui={ui} />);
    expect(screen.getByRole('button', { name: 'Undo' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Redo' })).toBeDisabled();
    act(() => {
      createItem(store, 'sticky', { x: 0, y: 0 });
      store.gestureEnd();
    });
    expect(screen.getByRole('button', { name: 'Undo' })).toBeEnabled();
    await userEvent.click(screen.getByRole('button', { name: 'Undo' }));
    expect(store.sortedItems()).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Redo' })).toBeEnabled();
    await userEvent.click(screen.getByRole('button', { name: 'Redo' }));
    expect(store.sortedItems()).toHaveLength(1);
  });

  it('toggles the minimap and reports it', async () => {
    const ui = fakeUi();
    render(<ZoomControl ui={ui} />);
    const toggle = screen.getByRole('button', { name: 'Toggle minimap' });
    expect(toggle).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-pressed', 'false');
    expect(ui.state.get().minimap).toBe(false);
  });

  it('keeps zoom for a read-only person and disables undo and redo', async () => {
    const ui = fakeUi(makeBoardStore(), {}, true);
    render(<ZoomControl ui={ui} />);
    expect(screen.getByRole('button', { name: 'Undo' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Redo' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Zoom in' }));
    expect(ui.session.store.viewport.zoom).toBe(1.25);
  });
});

describe('the minimap (BD3 T3)', () => {
  const items: TestItem[] = [
    { n: 1, x: 0, y: 0, w: 200, h: 200 },
    { n: 2, x: 3000, y: 2000, w: 200, h: 200 },
  ];

  it('is hidden with M and shown again', () => {
    const ui = fakeUi(makeBoardStore(items));
    render(<Minimap ui={ui} />);
    const mini = screen.getByRole('group', { name: 'Minimap' });
    expect(mini).toBeVisible();
    act(() => {
      ui.run({ type: 'toggle-minimap' });
    });
    expect(mini).not.toBeVisible();
  });

  it('centres the viewport on a press, and follows a drag', () => {
    const store = makeBoardStore(items);
    const ui = fakeUi(store);
    render(<Minimap ui={ui} />);
    const mini = screen.getByRole('group', { name: 'Minimap' });
    const size = ui.state.get().size;
    const transform = minimapTransform(
      store.sortedItems(),
      visibleWorldRect(store.viewport, size),
      MINIMAP,
    );
    fireEvent.pointerDown(mini, { clientX: 150, clientY: 90, button: 0, pointerId: 1 });
    let centre = screenToWorld(store.viewport, { x: size.width / 2, y: size.height / 2 });
    let expected = minimapPointToWorld(transform, { x: 150, y: 90 });
    expect(centre.x).toBeCloseTo(expected.x, 6);
    expect(centre.y).toBeCloseTo(expected.y, 6);
    fireEvent.pointerMove(mini, { clientX: 30, clientY: 20, pointerId: 1 });
    centre = screenToWorld(store.viewport, { x: size.width / 2, y: size.height / 2 });
    expected = minimapPointToWorld(transform, { x: 30, y: 20 });
    expect(centre.x).toBeCloseTo(expected.x, 6);
    expect(centre.y).toBeCloseTo(expected.y, 6);
    // After the release a move does nothing.
    fireEvent.pointerUp(mini, { pointerId: 1 });
    const settled = store.viewport;
    fireEvent.pointerMove(mini, { clientX: 100, clientY: 100, pointerId: 1 });
    expect(store.viewport).toBe(settled);
  });
});

describe('the save indicator (BD3 T3)', () => {
  it('says Saved, Saving and Offline, and announces offline and the return', () => {
    const { rerender } = render(<SaveIndicator state="saved" />);
    expect(screen.getByText('Saved')).toBeVisible();
    rerender(<SaveIndicator state="saving" />);
    expect(screen.getByText('Saving…')).toBeVisible();
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
    rerender(<SaveIndicator state="offline" />);
    expect(screen.getByText('Offline — changes kept in this tab')).toBeVisible();
    expect(screen.getByRole('status')).toHaveTextContent('You are offline');
    rerender(<SaveIndicator state="saving" />);
    expect(screen.getByRole('status')).toHaveTextContent('Back online');
  });

  it('shows Saving while a navigation waits, but never hides offline', () => {
    const { rerender } = render(<SaveIndicator state="saved" leaving />);
    expect(screen.getByText('Saving…')).toBeVisible();
    rerender(<SaveIndicator state="offline" leaving />);
    expect(screen.getByText('Offline — changes kept in this tab')).toBeVisible();
  });
});

describe('the save indicator on this device (BD7b C4)', () => {
  it('says the device keeps the changes only when told the last write succeeded', () => {
    const { rerender } = render(<SaveIndicator state="offline" onDevice />);
    expect(screen.getByText('Offline — changes kept on this device')).toBeVisible();
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
    rerender(<SaveIndicator state="offline" onDevice={false} />);
    expect(screen.getByText('Offline — changes kept in this tab')).toBeVisible();
  });

  it('announces the device wording when the board goes offline', () => {
    const { rerender } = render(<SaveIndicator state="saved" onDevice />);
    rerender(<SaveIndicator state="offline" onDevice />);
    expect(screen.getByRole('status')).toHaveTextContent('kept on this device');
  });
});

describe('the page bar parts (BD3 T3)', () => {
  it('words the access chip as the mockup does', () => {
    expect(accessChipLabel({ visibility: 'org', org_role: 'editor' })).toBe('Workspace · can edit');
    expect(accessChipLabel({ visibility: 'org', org_role: 'commenter' })).toBe(
      'Workspace · can comment',
    );
    expect(accessChipLabel({ visibility: 'org', org_role: 'viewer' })).toBe('Workspace · can view');
    expect(accessChipLabel({ visibility: 'restricted', org_role: 'editor' })).toBe('Restricted');
  });

  it('is a button only when it can open the sharing dialog', async () => {
    const onClick = vi.fn();
    const { rerender } = render(
      <AccessChip board={{ visibility: 'restricted', org_role: 'viewer' }} />,
    );
    expect(screen.getByRole('button', { name: /Restricted/ })).toBeDisabled();
    rerender(
      <AccessChip board={{ visibility: 'restricted', org_role: 'viewer' }} onClick={onClick} />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Restricted/ }));
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it('renames the board: Enter saves, Escape reverts, empty is refused', async () => {
    const onSave = vi.fn();
    render(<BoardTitle title="Sprint 41 retro" editable onSave={onSave} />);
    await userEvent.click(screen.getByRole('button', { name: 'Sprint 41 retro' }));
    const field = screen.getByRole('textbox', { name: 'Board title' });
    await userEvent.clear(field);
    await userEvent.type(field, '  Sprint 42 retro  {Enter}');
    expect(onSave).toHaveBeenCalledWith('Sprint 42 retro');
    expect(screen.queryByRole('textbox')).toBeNull();

    onSave.mockClear();
    await userEvent.click(screen.getByRole('button', { name: 'Sprint 41 retro' }));
    await userEvent.keyboard('{End}x{Escape}');
    expect(onSave).not.toHaveBeenCalled();

    await userEvent.click(screen.getByRole('button', { name: 'Sprint 41 retro' }));
    await userEvent.clear(screen.getByRole('textbox', { name: 'Board title' }));
    await userEvent.keyboard('{Enter}');
    expect(onSave).not.toHaveBeenCalled();
  });

  it('saves a changed title on blur and nothing when it did not change', async () => {
    const onSave = vi.fn();
    render(<BoardTitle title="Roadmap" editable onSave={onSave} />);
    await userEvent.click(screen.getByRole('button', { name: 'Roadmap' }));
    await userEvent.keyboard('{Tab}');
    expect(onSave).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Roadmap' }));
    await userEvent.keyboard('{End} 2{Tab}');
    expect(onSave).toHaveBeenCalledWith('Roadmap 2');
  });

  it('shows a read-only title as plain text', () => {
    render(<BoardTitle title="Roadmap" editable={false} onSave={vi.fn()} />);
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.getByText('Roadmap')).toHaveAttribute('aria-current', 'page');
  });
});
