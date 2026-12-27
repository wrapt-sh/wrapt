import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Meter } from './meter';

describe('Meter', () => {
  it('exposes a named meter with its value', () => {
    render(<Meter label="5-hour window" value={42} />);
    const meter = screen.getByRole('meter', { name: '5-hour window' });
    expect(meter).toHaveAttribute('aria-valuenow', '42');
    expect(meter).toHaveAttribute('aria-valuemin', '0');
    expect(meter).toHaveAttribute('aria-valuemax', '100');
    expect(meter).not.toHaveAttribute('data-level');
  });

  it('clamps the value to 0-100', () => {
    const { rerender } = render(<Meter label="Use" value={140} />);
    expect(screen.getByRole('meter')).toHaveAttribute('aria-valuenow', '100');
    rerender(<Meter label="Use" value={-5} />);
    expect(screen.getByRole('meter')).toHaveAttribute('aria-valuenow', '0');
  });

  it('turns hot above 60 and full above 90', () => {
    const { rerender } = render(<Meter label="Use" value={60} />);
    expect(screen.getByRole('meter')).not.toHaveAttribute('data-level');
    rerender(<Meter label="Use" value={61} />);
    expect(screen.getByRole('meter')).toHaveAttribute('data-level', 'hot');
    rerender(<Meter label="Use" value={90} />);
    expect(screen.getByRole('meter')).toHaveAttribute('data-level', 'hot');
    rerender(<Meter label="Use" value={91} />);
    expect(screen.getByRole('meter')).toHaveAttribute('data-level', 'full');
  });

  it('renders no fill and no value for null', () => {
    render(<Meter label="Weekly limit" value={null} />);
    expect(screen.queryByRole('meter')).toBeNull();
    const meter = screen.getByRole('img', { name: 'Weekly limit: not reported' });
    expect(meter).not.toHaveAttribute('aria-valuenow');
    expect(meter.querySelector('i')).toBeNull();
  });

  it('sizes the fill to the value', () => {
    render(<Meter label="Use" value={30} />);
    expect(screen.getByRole('meter').querySelector('i')).toHaveStyle({ width: '30%' });
  });
});
