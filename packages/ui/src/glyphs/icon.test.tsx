import { render, screen } from '@testing-library/react';
import { Search } from 'lucide-react';
import { describe, expect, it } from 'vitest';
import { Icon } from './icon';

describe('Icon', () => {
  it('is 16 px with stroke 1.7 and hidden from assistive tech by default', () => {
    const { container } = render(<Icon icon={Search} />);
    const svg = container.querySelector('svg');
    expect(svg).toHaveAttribute('width', '16');
    expect(svg).toHaveAttribute('height', '16');
    expect(svg).toHaveAttribute('stroke-width', '1.7');
    expect(svg).toHaveAttribute('aria-hidden', 'true');
    expect(screen.queryByRole('img')).toBeNull();
  });

  it('is a named image with a label', () => {
    render(<Icon icon={Search} label="Search" />);
    const img = screen.getByRole('img', { name: 'Search' });
    expect(img).not.toHaveAttribute('aria-hidden', 'true');
  });

  it('takes a size and className', () => {
    const { container } = render(<Icon icon={Search} size={20} className="text-fg-3" />);
    const svg = container.querySelector('svg');
    expect(svg).toHaveAttribute('width', '20');
    expect(svg).toHaveClass('text-fg-3');
  });
});
