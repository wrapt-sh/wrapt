import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Switch } from './switch';

describe('Switch', () => {
  it('draws the unchecked track in the 3:1 control line, not the decorative --line-2', () => {
    render(<Switch aria-label="Limit scopes" />);
    const track = screen.getByRole('switch', { name: 'Limit scopes' });
    expect(track.className).toContain('bg-line-control');
    expect(track.className).not.toContain('bg-line-2');
  });
});
