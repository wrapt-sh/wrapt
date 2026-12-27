import { render, screen, waitFor } from '@testing-library/react';
import { afterAll, describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import { ProseDiff } from './prose-diff';

afterAll(async () => {
  await page.viewport(414, 896);
});

describe('ProseDiff responsive layout @SHL-FR-61', () => {
  it('shows two columns at 860 px, inline at 859 px, and reacts to viewport changes', async () => {
    await page.viewport(860, 800);
    const { container } = render(
      <ProseDiff before="Keep old text" after="Keep new text" layout="side-by-side" />,
    );
    const region = screen.getByRole('region', { name: 'Text changes' });
    await waitFor(() => expect(region).toHaveAttribute('data-layout', 'side-by-side'));
    const before = screen.getByRole('group', { name: 'Before' });
    const after = screen.getByRole('group', { name: 'After' });
    expect(before.getBoundingClientRect().top).toBe(after.getBoundingClientRect().top);
    expect(after.getBoundingClientRect().left).toBeGreaterThan(before.getBoundingClientRect().left);
    expect(
      getComputedStyle(before.querySelector('[data-slot="diff-text"]') ?? before).whiteSpace,
    ).toBe('pre-wrap');
    await page.viewport(859, 800);
    await waitFor(() => expect(region).toHaveAttribute('data-layout', 'inline'));
    expect(screen.queryByRole('group', { name: 'Before' })).not.toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'After' })).not.toBeInTheDocument();
    expect(container.querySelectorAll('del')).toHaveLength(1);
    expect(container.querySelectorAll('ins')).toHaveLength(1);
    await page.viewport(860, 800);
    await waitFor(() => expect(screen.getByRole('group', { name: 'Before' })).toBeVisible());
  });

  it('stacks whole-text fallback columns below 860 px', async () => {
    await page.viewport(859, 800);
    render(
      <ProseDiff before={'a'.repeat(30_001)} after={'b'.repeat(30_001)} layout="side-by-side" />,
    );
    const before = screen.getByRole('group', { name: 'Before' });
    const after = screen.getByRole('group', { name: 'After' });
    expect(after.getBoundingClientRect().top).toBeGreaterThan(before.getBoundingClientRect().top);
    expect(after.getBoundingClientRect().left).toBe(before.getBoundingClientRect().left);
  });
});
