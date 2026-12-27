import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createRef } from 'react';
import { describe, expect, it } from 'vitest';
import { Textarea } from './textarea';

describe('Textarea', () => {
  it('associates a label, forwards its ref and rows, and accepts text', async () => {
    const user = userEvent.setup();
    const ref = createRef<HTMLTextAreaElement>();
    render(
      <>
        <label htmlFor="comment">Comment</label>
        <Textarea id="comment" ref={ref} rows={4} />
      </>,
    );
    const input = screen.getByRole('textbox', { name: 'Comment' });
    expect(ref.current).toBe(input);
    expect(input).toHaveAttribute('rows', '4');
    await user.type(input, 'Hello @maya');
    expect(input).toHaveValue('Hello @maya');
  });

  it('supports aria-invalid and an associated error', () => {
    render(
      <>
        <Textarea aria-label="Comment" aria-invalid aria-describedby="error" />
        <p id="error">Write a comment.</p>
      </>,
    );
    expect(screen.getByRole('textbox')).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByRole('textbox')).toHaveAccessibleDescription('Write a comment.');
  });

  it('disables editing', async () => {
    const user = userEvent.setup();
    render(<Textarea aria-label="Comment" disabled defaultValue="Saved" />);
    await user.type(screen.getByRole('textbox'), 'Changed');
    expect(screen.getByRole('textbox')).toBeDisabled();
    expect(screen.getByRole('textbox')).toHaveValue('Saved');
  });

  it('optionally grows and shrinks with content, including controlled updates', () => {
    const view = render(
      <Textarea aria-label="Comment" autoHeight value="One" onChange={() => undefined} />,
    );
    const input = screen.getByRole('textbox');
    Object.defineProperty(input, 'scrollHeight', { configurable: true, value: 120 });
    fireEvent.input(input);
    expect(input).toHaveStyle({ height: '120px' });
    Object.defineProperty(input, 'scrollHeight', { configurable: true, value: 48 });
    view.rerender(
      <Textarea aria-label="Comment" autoHeight value="Two" onChange={() => undefined} />,
    );
    expect(input).toHaveStyle({ height: '48px' });
  });
});
