import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Spinner } from './spinner';

describe('Spinner', () => {
  it('is a status with a visually hidden label', () => {
    render(<Spinner label="Running tool" />);
    const status = screen.getByRole('status');
    expect(status).toHaveTextContent('Running tool');
    expect(screen.getByText('Running tool')).toHaveClass('sr-only');
  });

  it('defaults the label and supports sizes', () => {
    const { rerender } = render(<Spinner />);
    expect(screen.getByRole('status')).toHaveTextContent('Loading');
    expect(screen.getByRole('status')).toHaveAttribute('data-size', 'sm');
    rerender(<Spinner size="md" />);
    expect(screen.getByRole('status')).toHaveAttribute('data-size', 'md');
  });

  it('stops rotating under reduced motion', () => {
    render(<Spinner />);
    expect(screen.getByRole('status').firstElementChild?.className).toContain(
      'motion-reduce:animate-none',
    );
  });
});
