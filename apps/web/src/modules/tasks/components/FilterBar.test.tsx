import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { FilterBar } from './FilterBar';

afterEach(() => vi.useRealTimers());

describe('compact task filter (D32)', () => {
  it('starts compact, widens on focus or a query, and keeps conditions in an anchored panel', async () => {
    const user = userEvent.setup();
    const { rerender } = render(
      <>
        <FilterBar value="" onChange={() => undefined} />
        <button>Outside</button>
      </>,
    );
    const input = screen.getByRole('textbox', { name: 'Filter tasks' });
    const field = input.closest('[data-task-filter]');
    if (!field) throw new Error('Missing filter field');
    expect(input).toHaveAttribute('placeholder', 'Filter tasks');
    expect(field).toHaveAttribute('data-expanded', 'false');
    expect(field).toHaveClass('w-[200px]', 'max-w-[360px]');
    await user.click(input);
    expect(field).toHaveAttribute('data-expanded', 'true');
    await user.click(screen.getByRole('button', { name: 'Outside' }));
    expect(field).toHaveAttribute('data-expanded', 'false');
    rerender(
      <>
        <FilterBar value="status:todo" onChange={() => undefined} />
        <button>Outside</button>
      </>,
    );
    expect(field).toHaveAttribute('data-expanded', 'true');
    expect(screen.queryByRole('region', { name: 'Filter conditions' })).toBeNull();
    await user.click(input);
    const panel = screen.getByRole('region', { name: 'Filter conditions' });
    expect(panel.parentElement).toBe(field);
    expect(panel).toHaveClass('absolute', 'top-full', 'right-0');
    expect(screen.getByRole('button', { name: 'Edit status:todo' })).toBeVisible();
    await user.keyboard('{Escape}');
    expect(input).toHaveFocus();
    expect(screen.queryByRole('region', { name: 'Filter conditions' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Outside' }));
    await user.click(input);
    expect(screen.getByRole('region', { name: 'Filter conditions' })).toBeVisible();
  });

  it('debounces valid DSL for 250ms and retains the last valid query when parsing fails', async () => {
    vi.useFakeTimers();
    const onChange = vi.fn();
    render(<FilterBar value="status:todo" onChange={onChange} />);
    const input = screen.getByRole('textbox', { name: 'Filter tasks' });
    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: 'status:todo priority:high' } });
    await act(() => vi.advanceTimersByTime(249));
    expect(onChange).not.toHaveBeenCalled();
    await act(() => vi.advanceTimersByTime(1));
    expect(onChange).toHaveBeenCalledWith('status:todo priority:high');
    onChange.mockClear();
    fireEvent.change(input, { target: { value: 'status:todo priority:' } });
    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByRole('status')).toHaveTextContent(/position/);
    expect(input).toHaveAttribute('aria-describedby', screen.getByRole('status').id);
    await act(() => vi.advanceTimersByTime(500));
    expect(onChange).not.toHaveBeenCalled();
  });

  it('keeps Saved conditions and editable chips usable inside the panel and dismisses on outside blur', async () => {
    const user = userEvent.setup();
    render(
      <>
        <FilterBar value="status:todo" savedConditions onChange={() => undefined} />
        <button>Outside</button>
      </>,
    );
    await user.click(screen.getByRole('textbox', { name: 'Filter tasks' }));
    expect(screen.getByText('Saved conditions')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Remove Saved conditions/ })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Edit status:todo' }));
    const edit = screen.getByRole('textbox', { name: 'Edit filter' });
    expect(edit).toHaveFocus();
    await user.clear(edit);
    await user.type(edit, 'status:in_progress{Enter}');
    expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue('status:in_progress');
    await user.click(screen.getByRole('button', { name: 'Outside' }));
    expect(screen.queryByRole('region', { name: 'Filter conditions' })).toBeNull();
  });
});
