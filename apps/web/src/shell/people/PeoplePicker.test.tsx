import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import axe from 'axe-core';
import { mockState } from '@/mocks/state';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mountComments, setupCommentTests } from '../comments/test-helpers';
import { PeoplePicker, type PeoplePickerProps } from './PeoplePicker';

setupCommentTests();
function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Missing people fixture');
  return value;
}
const tom = required(MOCK_USERS[1]).user.id;
const ines = required(MOCK_USERS[3]).user.id;
const lena = required(MOCK_USERS[5]).user.id;
const unknown = '0192f3a0-0000-7000-8000-000000000099';
const input = () => screen.getByRole('combobox', { name: 'Search people' });
const changeQuery = (value: string) => fireEvent.change(input(), { target: { value } });

async function start(props: PeoplePickerProps) {
  return mountComments(<PeoplePicker {...props} />);
}

describe('PeoplePicker @TSK-FR-04', () => {
  it.each([false, true])(
    'uses small titled avatars in the selected %s chip and picker rows',
    async (multiple) => {
      await start(
        multiple
          ? { label: 'Participants', multiple: true, value: [tom], onChange: vi.fn() }
          : { label: 'Assignee', value: tom, onChange: vi.fn() },
      );
      if (multiple) {
        const chip = await screen.findByTitle('@tom');
        expect(chip).toHaveClass('gap-[7px]');
        expect(chip.querySelector('[data-avatar]')).toHaveAttribute('title', 'Tom Becker');
        expect(chip.querySelector('[data-avatar]')).toHaveClass('size-5', 'text-[8.5px]');
      } else {
        // The mockup's `.psel`: the avatar sits beside the select-styled trigger.
        const trigger = screen.getByRole('combobox', { name: 'Assignee' });
        await waitFor(() => expect(trigger).toHaveTextContent('Tom Becker'));
        const avatar = required(trigger.parentElement).querySelector(':scope > [data-avatar]');
        expect(avatar).toHaveAttribute('title', 'Tom Becker');
        expect(avatar).toHaveClass('size-5', 'text-[8.5px]');
        expect(trigger).toHaveClass('border-line-control', 'bg-surface', 'max-w-[240px]');
      }
      await userEvent.click(
        screen.getByRole('combobox', { name: multiple ? 'Participants' : 'Assignee' }),
      );
      const row = await screen.findByRole('option', { name: /Tom Becker/ });
      expect(row.querySelector('[data-avatar]')).toHaveClass('size-5', 'text-[8.5px]');
      expect(row.querySelector('[data-avatar]')).toHaveAttribute('title', 'Tom Becker');
    },
  );
  it.each(['click', 'Enter', 'Space', 'ArrowDown'])(
    'opens with %s and lists Me before the active directory',
    async (method) => {
      await start({ label: 'Assignee', value: null, onChange: vi.fn() });
      const trigger = screen.getByRole('combobox', { name: 'Assignee' });
      expect(trigger).toHaveTextContent('No one');
      trigger.focus();
      if (method === 'click') await userEvent.click(trigger);
      else await userEvent.keyboard(method === 'Space' ? ' ' : `{${method}}`);
      await screen.findByRole('option', { name: /Tom Becker/ });
      expect(input()).toHaveFocus();
      expect(screen.getAllByRole('option')[0]).toHaveTextContent('Me');
      expect(
        screen.getAllByRole('option').filter((option) => option.textContent.includes('@maya')),
      ).toHaveLength(1);
      expect(screen.queryByRole('option', { name: /Lena Vogel/ })).toBeNull();
    },
  );

  it('searches, chooses with Enter, closes and returns focus to the trigger', async () => {
    const onChange = vi.fn();
    await start({
      label: 'Assignee',
      placeholder: 'Choose a person',
      value: null,
      onChange,
      id: 'assignee',
      className: 'assignee-field',
      allowNone: true,
    });
    const trigger = screen.getByRole('combobox', { name: 'Assignee' });
    expect(trigger).toHaveAttribute('id', 'assignee');
    expect(trigger.closest('.assignee-field')).not.toBeNull();
    expect(trigger).toHaveTextContent('Choose a person');
    await userEvent.click(trigger);
    changeQuery('to');
    const option = await screen.findByRole('option', { name: /Tom Becker/ });
    expect(option).toHaveAccessibleName('Tom Becker @tom');
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(onChange).toHaveBeenCalledExactlyOnceWith(tom);
    await waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
    expect(trigger).toHaveFocus();
  });

  it('clears with the first allowNone row and supports a custom noneLabel', async () => {
    const onChange = vi.fn();
    await start({
      label: 'Assignee',
      value: tom,
      onChange,
      allowNone: true,
      noneLabel: 'Unassigned',
    });
    await screen.findByText('Tom Becker');
    await userEvent.click(screen.getByRole('combobox', { name: 'Assignee' }));
    await screen.findByRole('option', { name: /Me/ });
    expect(screen.getAllByRole('option')[0]).toHaveTextContent('Unassigned');
    fireEvent.keyDown(input(), { key: 'Home' });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(onChange).toHaveBeenCalledExactlyOnceWith(null);
  });

  it('Escape closes without changing the value and returns focus', async () => {
    const onChange = vi.fn();
    await start({ label: 'Assignee', value: null, onChange });
    const trigger = screen.getByRole('combobox', { name: 'Assignee' });
    await userEvent.click(trigger);
    await screen.findByRole('listbox');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
    expect(onChange).not.toHaveBeenCalled();
    expect(trigger).toHaveFocus();
  });

  it('toggles multiple people with Enter and sends the full array while keeping the list open', async () => {
    const onChange = vi.fn();
    function Controlled() {
      const [value, setValue] = useState<string[]>([]);
      return (
        <PeoplePicker
          label="Participants"
          multiple
          value={value}
          onChange={(next) => {
            onChange(next);
            setValue(next);
          }}
        />
      );
    }
    await mountComments(<Controlled />);
    await userEvent.click(screen.getByRole('combobox', { name: 'Participants' }));
    changeQuery('to');
    await screen.findByRole('option', { name: /Tom Becker/ });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(onChange).toHaveBeenLastCalledWith([tom]);
    expect(input()).toHaveFocus();
    changeQuery('in');
    await screen.findByRole('option', { name: /Ines Moreau/ });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(onChange).toHaveBeenLastCalledWith([tom, ines]);
    expect(await screen.findByRole('button', { name: 'Remove Tom Becker' })).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Remove Ines Moreau' })).toBeVisible();
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(onChange).toHaveBeenLastCalledWith([tom]);
    expect(screen.getByRole('listbox')).toBeVisible();
  });

  it('removes named chips with their buttons and removes the last with Backspace only in an empty input', async () => {
    const onChange = vi.fn();
    await start({ label: 'Participants', multiple: true, value: [tom, ines], onChange });
    await userEvent.click(await screen.findByRole('button', { name: 'Remove Tom Becker' }));
    expect(onChange).toHaveBeenLastCalledWith([ines]);
    await userEvent.click(screen.getByRole('combobox', { name: 'Participants' }));
    await screen.findByRole('listbox');
    fireEvent.keyDown(input(), { key: 'Backspace' });
    expect(onChange).toHaveBeenLastCalledWith([tom]);
    onChange.mockClear();
    changeQuery('t');
    fireEvent.keyDown(input(), { key: 'Backspace' });
    expect(onChange).not.toHaveBeenCalled();
  });

  it('keeps exactly Tom and Ines selected as the active row crosses every option in both directions', async () => {
    await start({ label: 'Participants', multiple: true, value: [tom, ines], onChange: vi.fn() });
    await userEvent.click(screen.getByRole('combobox', { name: 'Participants' }));
    const list = await screen.findByRole('listbox', { name: 'People' });
    await within(list).findByRole('option', { name: /Tom Becker/ });
    expect(list).toHaveAttribute('aria-multiselectable', 'true');
    const options = within(list).getAllByRole('option');
    for (const direction of ['ArrowDown', 'ArrowUp']) {
      for (let i = 0; i < options.length; i++) {
        fireEvent.keyDown(input(), { key: direction });
        expect(
          options
            .filter((option) => option.getAttribute('aria-selected') === 'true')
            .map((option) => option.textContent),
        ).toEqual(
          options
            .filter((option) => /Tom Becker|Ines Moreau/.test(option.textContent))
            .map((option) => option.textContent),
        );
        for (const option of options)
          expect(option).toHaveAttribute(
            'aria-selected',
            String(/Tom Becker|Ines Moreau/.test(option.textContent)),
          );
        expect(options.find((option) => option.hasAttribute('data-highlighted'))?.id).toBe(
          input().getAttribute('aria-activedescendant'),
        );
      }
    }
  });

  it('uses active-row selection in single mode', async () => {
    await start({ label: 'Assignee', value: tom, onChange: vi.fn() });
    await userEvent.click(screen.getByRole('combobox', { name: 'Assignee' }));
    await screen.findByRole('option', { name: /Tom Becker/ });
    expect(screen.getByRole('listbox')).not.toHaveAttribute('aria-multiselectable');
    for (let i = 0; i < screen.getAllByRole('option').length; i++) {
      fireEvent.keyDown(input(), { key: 'ArrowDown' });
      for (const option of screen.getAllByRole('option'))
        expect(option).toHaveAttribute(
          'aria-selected',
          String(option.id === input().getAttribute('aria-activedescendant')),
        );
    }
  });

  it('shows inactive and invisible selections but never offers them as choices', async () => {
    await start({
      label: 'Participants',
      multiple: true,
      value: [lena, unknown],
      onChange: vi.fn(),
    });
    expect(await screen.findByText('Lena Vogel')).toBeVisible();
    expect(screen.getByText('(inactive)')).toBeVisible();
    expect(await screen.findByText('Unknown person')).toBeVisible();
    await userEvent.click(screen.getByRole('combobox', { name: 'Participants' }));
    await screen.findByRole('option', { name: /Tom Becker/ });
    expect(screen.queryByRole('option', { name: /Lena Vogel|Unknown person/ })).toBeNull();
  });

  it('does not offer a selected person who becomes inactive', async () => {
    required(mockState.users.find((person) => person.id === tom)).status = 'deactivated';
    await start({ label: 'Assignee', value: tom, onChange: vi.fn() });
    await screen.findByText('(inactive)');
    await userEvent.click(screen.getByRole('combobox', { name: 'Assignee' }));
    await screen.findByRole('option', { name: /Me/ });
    expect(screen.queryByRole('option', { name: /Tom Becker/ })).toBeNull();
  });

  it('ignores input and chip removals while disabled', async () => {
    const onChange = vi.fn();
    await start({ label: 'Participants', multiple: true, value: [tom], onChange, disabled: true });
    const trigger = screen.getByRole('combobox', { name: 'Participants' });
    expect(trigger).toBeDisabled();
    expect(await screen.findByRole('button', { name: 'Remove Tom Becker' })).toBeDisabled();
    await userEvent.click(trigger);
    fireEvent.keyDown(trigger, { key: 'ArrowDown' });
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(onChange).not.toHaveBeenCalled();
  });

  it('has no accessibility violations with the multiple picker open', async () => {
    await start({ label: 'Participants', multiple: true, value: [tom, ines], onChange: vi.fn() });
    await userEvent.click(screen.getByRole('combobox', { name: 'Participants' }));
    await screen.findByRole('option', { name: /Tom Becker/ });
    const results = await axe.run(document.body, {
      rules: { 'color-contrast': { enabled: false }, region: { enabled: false } },
    });
    expect(results.violations).toEqual([]);
  });
});
