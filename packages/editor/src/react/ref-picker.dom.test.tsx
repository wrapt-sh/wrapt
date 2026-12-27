import type { Editor } from '@tiptap/core';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { serializeMarkdown } from '../markdown/index.ts';
import type { EditorHostServices, EditorPreset, RefSuggestion } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { editorIn, makeServices, press as rawPress, typeText, type Key } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

afterEach(() => {
  vi.useRealTimers();
});

/** A key press, with React allowed to render what the store changed. */
function press(editor: Editor, key: Key): boolean {
  let handled = false;
  act(() => {
    handled = rawPress(editor, key);
  });
  return handled;
}

/** The picker's own status region (the uploads have another, always present). */
const pickerStatus = (): HTMLElement =>
  within(screen.getByRole('listbox').closest('.wrapt-ref-picker') as HTMLElement).getByRole(
    'status',
  );

const DOWN: Key = { key: 'ArrowDown', keyCode: 40 };
const UP: Key = { key: 'ArrowUp', keyCode: 38 };
const ENTER: Key = { key: 'Enter', keyCode: 13 };
const TAB: Key = { key: 'Tab', keyCode: 9 };
const ESC: Key = { key: 'Escape', keyCode: 27 };

const ROWS: RefSuggestion[] = [
  { ref: 'T-205', kind: 'task', title: 'Fix the login redirect' },
  { ref: 'N-12', kind: 'note', title: 'Onboarding checklist' },
  { ref: 'C-3', kind: 'company', title: 'Acme Corp' },
];

type Search = (q: string, signal: AbortSignal) => Promise<RefSuggestion[]>;

async function mount(
  searchRefs: Search,
  preset: EditorPreset = 'note',
  extra: Partial<EditorHostServices> = {},
): Promise<Editor> {
  const { container } = render(
    <RichTextEditorImpl preset={preset} services={makeServices({ searchRefs, ...extra })} />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(container);
  editor.commands.focus('end');
  vi.useFakeTimers();
  return editor;
}

/** Types, then lets the 150 ms debounce and the promise settle. */
async function typeAndSettle(editor: Editor, text: string): Promise<void> {
  await act(async () => {
    typeText(editor, text);
    await vi.advanceTimersByTimeAsync(150);
  });
}

const found = (rows: RefSuggestion[]): Search => vi.fn(() => Promise.resolve(rows));

describe('the [[ picker', () => {
  it('sends no request for an empty query', async () => {
    const search = vi.fn(found(ROWS));
    const editor = await mount(search);
    await typeAndSettle(editor, '[[');
    expect(search).not.toHaveBeenCalled();
    expect(screen.queryAllByRole('option')).toHaveLength(0);
  });

  it('debounces 150 ms and aborts the previous request on each keystroke', async () => {
    const signals: AbortSignal[] = [];
    const search = vi.fn<Search>((_q, signal) => {
      signals.push(signal);
      return Promise.resolve(ROWS);
    });
    const editor = await mount(search);
    await act(async () => {
      typeText(editor, '[[lo');
      await vi.advanceTimersByTimeAsync(100);
      typeText(editor, 'g');
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(search).not.toHaveBeenCalled();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60);
    });
    expect(search).toHaveBeenCalledTimes(1);
    expect(search.mock.calls[0]?.[0]).toBe('log');
    await act(async () => {
      typeText(editor, 'i');
      await vi.advanceTimersByTimeAsync(150);
    });
    expect(search).toHaveBeenCalledTimes(2);
    expect(signals[0]?.aborted).toBe(true);
    expect(signals[1]?.aborted).toBe(false);
  });

  it('aborts an in-flight request at once when the next key is typed', async () => {
    const signals: AbortSignal[] = [];
    const editor = await mount((_q, signal) => {
      signals.push(signal);
      return new Promise<RefSuggestion[]>(() => undefined);
    });
    await typeAndSettle(editor, '[[a');
    expect(signals).toHaveLength(1);
    await act(async () => {
      typeText(editor, 'b');
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(signals[0]?.aborted).toBe(true);
  });

  it('lists at most 8 rows with ref, kind and title', async () => {
    const many = Array.from({ length: 12 }, (_, i) => ({
      ref: `T-${String(i + 1)}`,
      kind: 'task',
      title: `Task number ${String(i + 1)}`,
    }));
    const editor = await mount(found(many));
    await typeAndSettle(editor, '[[task');
    const options = screen.getAllByRole('option');
    expect(options).toHaveLength(8);
    expect(options[0]).toHaveTextContent('T-1');
    expect(options[0]).toHaveTextContent('task');
    expect(options[0]).toHaveTextContent('Task number 1');
  });

  it('has the combobox attributes and announces the count politely', async () => {
    const editor = await mount(found(ROWS));
    const box = screen.getByRole('textbox');
    expect(box).not.toHaveAttribute('aria-expanded');
    await typeAndSettle(editor, '[[a');
    const listbox = screen.getByRole('listbox');
    expect(box).toHaveAttribute('aria-expanded', 'true');
    expect(box).toHaveAttribute('role', 'combobox');
    expect(box).toHaveAttribute('aria-controls', listbox.id);
    const options = screen.getAllByRole('option');
    expect(box).toHaveAttribute('aria-activedescendant', options[0]?.id);
    expect(options[0]).toHaveAttribute('aria-selected', 'true');
    expect(options[1]).toHaveAttribute('aria-selected', 'false');
    const status = pickerStatus();
    expect(status).toHaveAttribute('aria-live', 'polite');
    expect(status).toHaveTextContent('3 results');
  });

  it('arrows move the active row (and wrap); Enter inserts the chip and removes [[query', async () => {
    const editor = await mount(found(ROWS));
    typeText(editor, 'see ');
    await typeAndSettle(editor, '[[a');
    expect(press(editor, DOWN)).toBe(true);
    const options = screen.getAllByRole('option');
    expect(options[1]).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('combobox')).toHaveAttribute('aria-activedescendant', options[1]?.id);
    expect(press(editor, UP)).toBe(true);
    expect(press(editor, UP)).toBe(true);
    expect(screen.getAllByRole('option')[2]).toHaveAttribute('aria-selected', 'true');
    expect(press(editor, ENTER)).toBe(true);
    expect(editor.getJSON().content[0]?.content).toEqual([
      { type: 'text', text: 'see ' },
      { type: 'entityRef', attrs: { ref: 'C-3', label: null } },
    ]);
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(screen.getByRole('textbox')).not.toHaveAttribute('aria-expanded');
    expect(screen.getByRole('textbox')).toHaveAttribute('aria-multiline', 'true');
  });

  it('Tab inserts the active row', async () => {
    const editor = await mount(found(ROWS));
    await typeAndSettle(editor, '[[log');
    expect(press(editor, TAB)).toBe(true);
    expect(editor.getJSON().content[0]?.content).toEqual([
      { type: 'entityRef', attrs: { ref: 'T-205', label: null } },
    ]);
  });

  it('Escape closes and keeps the text, and typing on does not reopen it', async () => {
    const editor = await mount(found(ROWS));
    await typeAndSettle(editor, '[[lo');
    expect(press(editor, ESC)).toBe(true);
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(editor.getText()).toBe('[[lo');
    await typeAndSettle(editor, 'g');
    expect(screen.queryByRole('listbox')).toBeNull();
    // A new [[ opens it again.
    await typeAndSettle(editor, ' [[x');
    expect(screen.getByRole('listbox')).toBeInTheDocument();
  });

  it('a click on a row inserts it', async () => {
    const editor = await mount(found(ROWS));
    await typeAndSettle(editor, '[[a');
    fireEvent.mouseDown(screen.getAllByRole('option')[1] as HTMLElement);
    fireEvent.click(screen.getAllByRole('option')[1] as HTMLElement);
    expect(editor.getJSON().content[0]?.content).toEqual([
      { type: 'entityRef', attrs: { ref: 'N-12', label: null } },
    ]);
  });

  it('Enter and Tab do nothing special while there are no rows', async () => {
    const editor = await mount(found([]));
    await typeAndSettle(editor, '[[zzz');
    expect(pickerStatus()).toHaveTextContent('No matches');
    expect(press(editor, TAB)).toBe(false);
    expect(editor.getText()).toBe('[[zzz');
  });

  it('shows "Search failed" when the request fails, and recovers on the next query', async () => {
    let fail = true;
    const editor = await mount(() =>
      fail ? Promise.reject(new Error('boom')) : Promise.resolve(ROWS),
    );
    await typeAndSettle(editor, '[[a');
    expect(pickerStatus()).toHaveTextContent('Search failed');
    fail = false;
    await typeAndSettle(editor, 'b');
    expect(screen.getAllByRole('option')).toHaveLength(3);
  });

  it('is not offered in the description preset', async () => {
    const search = vi.fn(found(ROWS));
    const editor = await mount(search, 'description');
    await typeAndSettle(editor, '[[a');
    expect(search).not.toHaveBeenCalled();
    expect(screen.queryByRole('listbox')).toBeNull();
  });

  it('comment: [[ta searches refs; ArrowDown and Enter insert a chip', async () => {
    const search = found([
      { ref: 'T-2', kind: 'task', title: 'Another task' },
      { ref: 'T-1', kind: 'task', title: 'The task' },
    ]);
    const editor = await mount(search, 'comment');
    await typeAndSettle(editor, '[[ta');
    expect(search).toHaveBeenLastCalledWith('ta', expect.any(AbortSignal));
    expect(screen.getAllByRole('option')).toHaveLength(2);
    expect(press(editor, DOWN)).toBe(true);
    expect(press(editor, ENTER)).toBe(true);
    expect(editor.getJSON().content[0]?.content).toEqual([
      { type: 'entityRef', attrs: { ref: 'T-1', label: null } },
    ]);
    expect(serializeMarkdown(editor.getJSON())).toBe('[[T-1]]\n');
    expect(screen.queryByRole('listbox')).toBeNull();
  });

  it('comment: Escape closes the list, keeps typed text and prevents the host keydown', async () => {
    const editor = await mount(found(ROWS), 'comment');
    await typeAndSettle(editor, '[[ta');
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    const hostKeydown = vi.fn<(event: KeyboardEvent) => void>();
    const host = editor.view.dom.parentElement as HTMLElement;
    host.addEventListener('keydown', hostKeydown);
    expect(press(editor, ESC)).toBe(true);
    expect(hostKeydown.mock.calls[0]?.[0].defaultPrevented).toBe(true);
    host.removeEventListener('keydown', hostKeydown);
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(editor.getText()).toBe('[[ta');
  });

  it('closes when the caret leaves the query', async () => {
    const editor = await mount(found(ROWS));
    await typeAndSettle(editor, '[[a');
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    await act(async () => {
      editor.commands.setTextSelection(1);
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.queryByRole('listbox')).toBeNull();
  });
});
