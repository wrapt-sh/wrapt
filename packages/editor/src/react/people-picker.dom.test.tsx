import type { Editor } from '@tiptap/core';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { serializeMarkdown } from '../markdown/index.ts';
import type { EditorPreset, PersonSuggestion } from '../types.ts';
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

function press(editor: Editor, key: Key): boolean {
  let handled = false;
  act(() => {
    handled = rawPress(editor, key);
  });
  return handled;
}

const DOWN: Key = { key: 'ArrowDown', keyCode: 40 };
const ENTER: Key = { key: 'Enter', keyCode: 13 };
const TAB: Key = { key: 'Tab', keyCode: 9 };
const ESC: Key = { key: 'Escape', keyCode: 27 };

const PEOPLE: PersonSuggestion[] = [
  { user_id: 'u-tom', handle: '@tom', name: 'Tom Becker' },
  { user_id: 'u-maya', handle: '@maya', name: 'Maya Ortiz' },
  { user_id: 'u-bad', handle: '@jo.', name: 'Jo Example' },
];

type Search = (q: string, signal: AbortSignal) => Promise<PersonSuggestion[]>;

async function mount(searchPeople: Search, preset: EditorPreset = 'note'): Promise<Editor> {
  const { container } = render(
    <RichTextEditorImpl preset={preset} services={makeServices({ searchPeople })} />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(container);
  editor.commands.focus('end');
  vi.useFakeTimers();
  return editor;
}

async function typeAndSettle(editor: Editor, text: string): Promise<void> {
  await act(async () => {
    typeText(editor, text);
    await vi.advanceTimersByTimeAsync(150);
  });
}

const found = (rows: PersonSuggestion[]): Search => vi.fn(() => Promise.resolve(rows));

describe('the @ people picker', () => {
  it('comment: @ma searches people, lists at most 6 rows and Enter inserts @maya', async () => {
    const rows: PersonSuggestion[] = [
      PEOPLE[1] as PersonSuggestion,
      ...Array.from({ length: 8 }, (_, i) => ({
        user_id: `u-match-${String(i)}`,
        handle: `@match${String(i)}`,
        name: `Match ${String(i)}`,
      })),
    ];
    const search = found(rows);
    const editor = await mount(search, 'comment');
    await typeAndSettle(editor, '@ma');
    expect(search).toHaveBeenLastCalledWith('ma', expect.any(AbortSignal));
    expect(screen.getAllByRole('option')).toHaveLength(6);
    expect(screen.getAllByRole('option')[0]).toHaveTextContent('Maya Ortiz');
    expect(press(editor, ENTER)).toBe(true);
    expect(editor.getJSON().content[0]?.content?.[0]).toEqual({
      type: 'mention',
      attrs: { handle: 'maya', user_id: null },
    });
    expect(serializeMarkdown(editor.getJSON())).toBe('@maya\n');
    expect(editor.getJSON().content).toHaveLength(1);
  });

  it('opens for @ at the start and after a space, and searches the empty query', async () => {
    const search = vi.fn(found(PEOPLE));
    const editor = await mount(search);
    await typeAndSettle(editor, '@');
    expect(search).toHaveBeenCalledTimes(1);
    expect(search.mock.calls[0]?.[0]).toBe('');
    expect(screen.getByRole('listbox', { name: 'People' })).toBeInTheDocument();
    expect(screen.getAllByRole('option')).toHaveLength(3);
  });

  it('does not open for a@b (an address) or a path', async () => {
    const search = vi.fn(found(PEOPLE));
    const editor = await mount(search);
    await typeAndSettle(editor, 'a@b');
    await typeAndSettle(editor, ' x/@y');
    expect(search).not.toHaveBeenCalled();
    expect(screen.queryByRole('listbox')).toBeNull();
  });

  it('searches the handle characters typed after @, debounced, aborting the previous request', async () => {
    const signals: AbortSignal[] = [];
    const search = vi.fn<Search>((_q, signal) => {
      signals.push(signal);
      return Promise.resolve(PEOPLE);
    });
    const editor = await mount(search);
    await act(async () => {
      typeText(editor, 'hi @to');
      await vi.advanceTimersByTimeAsync(100);
      typeText(editor, 'm');
      await vi.advanceTimersByTimeAsync(100);
    });
    expect(search).not.toHaveBeenCalled();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60);
    });
    expect(search).toHaveBeenCalledTimes(1);
    expect(search.mock.calls[0]?.[0]).toBe('tom');
    await act(async () => {
      typeText(editor, 'x');
      await vi.advanceTimersByTimeAsync(150);
    });
    expect(signals[0]?.aborted).toBe(true);
    expect(signals[1]?.aborted).toBe(false);
  });

  it('closes when a character that ends the handle is typed', async () => {
    const editor = await mount(found(PEOPLE));
    await typeAndSettle(editor, '@to');
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    await typeAndSettle(editor, ' ');
    expect(screen.queryByRole('listbox')).toBeNull();
  });

  it('lists at most 6 rows with the name and @handle', async () => {
    const many = Array.from({ length: 9 }, (_, i) => ({
      user_id: `u-${String(i)}`,
      handle: `@p${String(i)}`,
      name: `Person ${String(i)}`,
    }));
    const editor = await mount(found(many));
    await typeAndSettle(editor, '@p');
    const options = screen.getAllByRole('option');
    expect(options).toHaveLength(6);
    expect(options[0]).toHaveTextContent('Person 0');
    expect(options[0]).toHaveTextContent('@p0');
  });

  it('has the combobox attributes and the same id scheme as the ref picker', async () => {
    const editor = await mount(found(PEOPLE));
    await typeAndSettle(editor, '@t');
    const box = screen.getByRole('combobox');
    const listbox = screen.getByRole('listbox');
    expect(box).toHaveAttribute('aria-expanded', 'true');
    expect(box).toHaveAttribute('aria-controls', listbox.id);
    expect(listbox.id).toMatch(/^wrapt-ref-picker-\d+$/);
    const options = screen.getAllByRole('option');
    expect(box).toHaveAttribute('aria-activedescendant', options[0]?.id);
    expect(options[0]?.id).toBe(`${listbox.id}-option-0`);
  });

  it('arrows move; Enter inserts a mention node and a space, never \\@', async () => {
    const editor = await mount(found(PEOPLE));
    typeText(editor, 'cc ');
    await typeAndSettle(editor, '@t');
    expect(press(editor, DOWN)).toBe(true);
    expect(screen.getAllByRole('option')[1]).toHaveAttribute('aria-selected', 'true');
    expect(press(editor, ENTER)).toBe(true);
    expect(editor.getJSON().content[0]?.content).toEqual([
      { type: 'text', text: 'cc ' },
      { type: 'mention', attrs: { handle: 'maya', user_id: null } },
      { type: 'text', text: ' ' },
    ]);
    expect(screen.queryByRole('listbox')).toBeNull();
  });

  it('Tab chooses the active row', async () => {
    const editor = await mount(found(PEOPLE));
    await typeAndSettle(editor, '@to');
    expect(press(editor, TAB)).toBe(true);
    expect(editor.getJSON().content[0]?.content?.[0]).toEqual({
      type: 'mention',
      attrs: { handle: 'tom', user_id: null },
    });
  });

  it('a click on a row chooses it', async () => {
    const editor = await mount(found(PEOPLE));
    await typeAndSettle(editor, '@a');
    const row = screen.getAllByRole('option')[1] as HTMLElement;
    fireEvent.mouseDown(row);
    fireEvent.click(row);
    expect(editor.getJSON().content[0]?.content?.[0]).toMatchObject({
      type: 'mention',
      attrs: { handle: 'maya' },
    });
  });

  it('lists a handle mention extraction would cut as disabled, and cannot choose it', async () => {
    const editor = await mount(found(PEOPLE));
    await typeAndSettle(editor, '@j');
    const bad = screen.getAllByRole('option')[2] as HTMLElement;
    expect(bad).toHaveAttribute('aria-disabled', 'true');
    expect(bad).toHaveTextContent("Can't be mentioned: the handle ends with ‘.’");
    fireEvent.mouseDown(bad);
    fireEvent.click(bad);
    expect(editor.getText()).toBe('@j');
    press(editor, DOWN);
    press(editor, DOWN);
    expect(bad).toHaveAttribute('aria-selected', 'true');
    press(editor, ENTER);
    expect(editor.getText()).toBe('@j');
  });

  it('Escape closes and keeps the text; the next @ reopens', async () => {
    const editor = await mount(found(PEOPLE));
    await typeAndSettle(editor, '@to');
    expect(press(editor, ESC)).toBe(true);
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(editor.getText()).toBe('@to');
    await typeAndSettle(editor, 'm');
    expect(screen.queryByRole('listbox')).toBeNull();
    await typeAndSettle(editor, ' @a');
    expect(screen.getByRole('listbox')).toBeInTheDocument();
  });

  it('shows "No matches"', async () => {
    const editor = await mount(found([]));
    await typeAndSettle(editor, '@zz');
    expect(screen.getByText('No matches')).toBeInTheDocument();
  });

  it('works in the description preset, where the [[ picker stays off', async () => {
    const refs = vi.fn(() => Promise.resolve([]));
    const { container } = render(
      <RichTextEditorImpl
        preset="description"
        services={makeServices({ searchPeople: found(PEOPLE), searchRefs: refs })}
      />,
    );
    await screen.findAllByRole('textbox');
    const editor = editorIn(container);
    editor.commands.focus('end');
    vi.useFakeTimers();
    await typeAndSettle(editor, '[[ab');
    expect(refs).not.toHaveBeenCalled();
    await typeAndSettle(editor, ' @t');
    expect(screen.getByRole('listbox', { name: 'People' })).toBeInTheDocument();
  });

  it('is not offered while the editor is read-only', async () => {
    const search = vi.fn(found(PEOPLE));
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        readOnly
        services={makeServices({ searchPeople: search })}
      />,
    );
    await screen.findByRole('textbox');
    const editor = editorIn(container);
    vi.useFakeTimers();
    await act(async () => {
      editor.view.dispatch(editor.state.tr.insertText('@to', 1));
      editor.commands.setTextSelection(4);
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(search).not.toHaveBeenCalled();
    expect(screen.queryByRole('listbox')).toBeNull();
  });
});
