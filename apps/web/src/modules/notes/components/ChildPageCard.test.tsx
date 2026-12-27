import { ApiError } from '@wrapt/api-client/query';
import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Note } from '../types';

/*
 * The card reads its page through the shell's entity cache (`useEntity`); the module's own tests
 * stand in for it, as refs.test.tsx does.
 */
const entity: { data: unknown; isError: boolean; error: unknown } = {
  data: undefined,
  isError: false,
  error: null,
};

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: () => entity,
}));

const { ChildPageCard } = await import('./ChildPageCard');

const PAGE: Pick<Note, 'title' | 'icon'> = { title: 'Pricing page copy', icon: '💰' };

beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  entity.error = null;
});
afterEach(cleanup);

const card = () => render(<ChildPageCard noteKey="N-4" />);

describe('the sub-page card', () => {
  it('shows the page icon and title, never the key, and shows nothing but a placeholder while loading', () => {
    const { container, rerender } = card();
    expect(container.querySelector('[data-state="loading"]')).not.toBeNull();
    expect(container).not.toHaveTextContent('N-4');
    entity.data = PAGE;
    rerender(<ChildPageCard noteKey="N-4" />);
    expect(screen.getByText(PAGE.title)).toBeVisible();
    expect(container).toHaveTextContent('💰');
    expect(container).not.toHaveTextContent('N-4');
  });

  it('falls back to the page glyph and "Untitled"', () => {
    entity.data = { title: '', icon: null };
    const { container } = card();
    expect(screen.getByText('Untitled')).toBeVisible();
    expect(container.querySelector('svg')).not.toBeNull();
  });

  it.each([404, 403])('says "Page not available" for a %i', (status) => {
    entity.isError = true;
    entity.error = new ApiError({ kind: status === 404 ? 'not_found' : 'forbidden', status });
    const { container } = card();
    expect(screen.getByText('Page not available')).toBeVisible();
    expect(container).not.toHaveTextContent('N-4');
  });

  it('follows a rename in the entity cache', () => {
    entity.data = PAGE;
    const { container, rerender } = card();
    expect(container).toHaveTextContent(PAGE.title);
    entity.data = { ...PAGE, title: 'Renamed page' };
    rerender(<ChildPageCard noteKey="N-4" />);
    expect(container).toHaveTextContent('Renamed page');
  });
});
