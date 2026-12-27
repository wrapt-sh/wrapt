import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { PickerList, type PickerOption } from './picker-list';

const options: PickerOption[] = [
  { value: '0', label: 'No priority', hint: '0' },
  { value: '1', label: 'Urgent', hint: '1', keywords: 'asap' },
  { value: '2', label: 'High', hint: '2' },
  { value: '3', label: 'Medium', hint: '3', disabled: true },
  { value: '4', label: 'Low', hint: '4' },
];

function setup(props: Partial<Parameters<typeof PickerList>[0]> = {}) {
  const onPick = vi.fn();
  const outer = vi.fn();
  render(
    // eslint-disable-next-line jsx-a11y/no-static-element-interactions -- records keys that bubble out
    <div onKeyDown={outer}>
      <PickerList
        label="Change priority to…"
        options={options}
        selected={['2']}
        onPick={onPick}
        {...props}
      />
    </div>,
  );
  const input = screen.getByRole('combobox', { name: 'Change priority to…' });
  return { onPick, outer, input };
}

const active = (input: HTMLElement) =>
  document.getElementById(input.getAttribute('aria-activedescendant') ?? '')?.textContent ?? '';

describe('PickerList', () => {
  it('names an option by its label alone and exposes the hint as a key shortcut', () => {
    setup();
    const high = screen.getByRole('option', { name: 'High' });
    expect(high).toHaveAttribute('aria-keyshortcuts', '2');
  });

  it('renders a listbox with options, the selected one checked and active first', () => {
    const { input } = setup();
    expect(input).toHaveAttribute('placeholder', 'Change priority to…');
    const list = screen.getByRole('listbox');
    expect(input).toHaveAttribute('aria-controls', list.id);
    expect(list).not.toHaveAttribute('aria-multiselectable');
    expect(screen.getAllByRole('option')).toHaveLength(5);
    expect(screen.getByRole('option', { name: /High/ })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('option', { name: /Urgent/ })).toHaveAttribute(
      'aria-selected',
      'false',
    );
    expect(active(input)).toContain('High');
  });

  it('marks multi lists aria-multiselectable', () => {
    setup({ multi: true });
    expect(screen.getByRole('listbox')).toHaveAttribute('aria-multiselectable', 'true');
  });

  it('filters case-insensitively over label and keywords and shows the empty text', async () => {
    const user = userEvent.setup();
    const { input } = setup({ emptyText: 'Nothing here' });
    await user.type(input, 'URG');
    expect(screen.getAllByRole('option')).toHaveLength(1);
    await user.clear(input);
    await user.type(input, 'asap');
    expect(screen.getByRole('option', { name: /Urgent/ })).toBeInTheDocument();
    await user.clear(input);
    await user.type(input, 'zzz');
    expect(screen.queryAllByRole('option')).toHaveLength(0);
    expect(screen.getByText('Nothing here')).toBeInTheDocument();
  });

  it('moves with arrows, wraps, skips disabled, and Home and End jump', async () => {
    const user = userEvent.setup();
    const { input } = setup({ selected: [] });
    input.focus();
    expect(active(input)).toContain('No priority');
    await user.keyboard('{ArrowUp}');
    expect(active(input)).toContain('Low');
    await user.keyboard('{ArrowDown}');
    expect(active(input)).toContain('No priority');
    await user.keyboard('{ArrowDown}{ArrowDown}');
    expect(active(input)).toContain('High');
    await user.keyboard('{ArrowDown}');
    expect(active(input)).toContain('Low');
    await user.keyboard('{Home}');
    expect(active(input)).toContain('No priority');
    await user.keyboard('{End}');
    expect(active(input)).toContain('Low');
  });

  it('picks the active option on Enter and on click', async () => {
    const user = userEvent.setup();
    const { input, onPick } = setup({ selected: [] });
    input.focus();
    await user.keyboard('{ArrowDown}{Enter}');
    expect(onPick).toHaveBeenLastCalledWith('1');
    await user.click(screen.getByRole('option', { name: /Low/ }));
    expect(onPick).toHaveBeenLastCalledWith('4');
    await user.click(screen.getByRole('option', { name: /Medium/ }));
    expect(onPick).toHaveBeenCalledTimes(2);
  });

  it('picks by digit only when numbered and the filter is empty', async () => {
    const user = userEvent.setup();
    const first = setup();
    first.input.focus();
    await user.keyboard('2');
    expect(first.onPick).not.toHaveBeenCalled();
    expect(first.input).toHaveValue('2');
  });

  it('numbered lists pick the option whose hint matches the digit', async () => {
    const user = userEvent.setup();
    const { input, onPick } = setup({ numbered: true });
    input.focus();
    await user.keyboard('1');
    expect(onPick).toHaveBeenLastCalledWith('1');
    expect(input).toHaveValue('');
    // 3 is a disabled option: nothing is picked and the digit lands in the filter.
    await user.keyboard('3');
    expect(onPick).toHaveBeenCalledTimes(1);
    expect(input).toHaveValue('3');
    await user.keyboard('x1');
    expect(onPick).toHaveBeenCalledTimes(1);
    expect(input).toHaveValue('3x1');
  });

  it('calls onBack on ArrowLeft only when the filter is empty', async () => {
    const user = userEvent.setup();
    const onBack = vi.fn();
    const { input, outer } = setup({ onBack });
    input.focus();
    await user.type(input, 'u{ArrowLeft}');
    expect(onBack).not.toHaveBeenCalled();
    await user.clear(input);
    outer.mockClear();
    await user.keyboard('{ArrowLeft}');
    expect(onBack).toHaveBeenCalledTimes(1);
    expect(outer).not.toHaveBeenCalled();
  });

  it('stops propagation of handled and printable keys but lets Escape bubble', async () => {
    const user = userEvent.setup();
    const { input, outer } = setup();
    input.focus();
    for (const key of ['{ArrowDown}', '{ArrowUp}', '{Home}', '{End}', '{Enter}', 'a', ' ']) {
      await user.keyboard(key);
    }
    expect(outer).not.toHaveBeenCalled();
    await user.keyboard('{Escape}');
    expect(outer).toHaveBeenCalledTimes(1);
  });

  it('calls onEscape and stops Escape when given', () => {
    const onEscape = vi.fn();
    const { input, outer } = setup({ onEscape });
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(onEscape).toHaveBeenCalledTimes(1);
    expect(outer).not.toHaveBeenCalled();
  });

  it('focuses the filter with focusOnOpen and renders the footer', () => {
    const { input } = setup({ focusOnOpen: true, footer: <p>Footer note</p> });
    expect(input).toHaveFocus();
    expect(screen.getByText('Footer note')).toBeInTheDocument();
  });

  it('reports the filter text', async () => {
    const user = userEvent.setup();
    const onQueryChange = vi.fn();
    const { input } = setup({ onQueryChange });
    await user.type(input, 'hi');
    expect(onQueryChange).toHaveBeenLastCalledWith('hi');
  });
});
