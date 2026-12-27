import { cleanup, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Note } from './types';

const entity: { data: unknown; isError: boolean; isPlaceholderData: boolean } = {
  data: undefined,
  isError: false,
  isPlaceholderData: false,
};
const user = { id: 'u-maya', name: 'Maya Lind', handle: '@maya', role: 'admin' as const };
const requests: string[] = [];
const DIRECTORY: Record<string, string> = { 'u-maya': 'Maya Lind', 'u-tom': 'Tom Becker' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: (ref: string) => {
    requests.push(ref);
    return entity;
  },
  useCurrentUser: () => user,
  // The directory is the shell's; a person it does not list reads like the SDK's wording.
  PersonName: ({ userId }: { userId: string }): ReactNode => (
    <span>{DIRECTORY[userId] ?? 'Unknown person'}</span>
  ),
  EntityChip: ({ refId, title }: { refId: string; title?: string }): ReactNode => (
    <span data-testid="chip">{`${refId} ${title ?? ''}`.trim()}</span>
  ),
}));

const { NoteHoverCard, NotePeek } = await import('./refs');

const NOTE = {
  id: '0198f0c0-0000-7000-8000-000000000004',
  key: 'N-4',
  ref: 'N-4',
  version: 3,
  updated_at: '2026-10-23T09:00:00Z',
  title: 'Pricing page copy',
  icon: '💰',
  space: { id: 's1', name: 'Product', kind: 'workspace' },
  parent: 'N-2',
  breadcrumbs: [
    { key: 'N-1', title: 'Roadmap' },
    { key: 'N-2', title: 'Q4 plan' },
  ],
  owner_id: 'u-maya',
  attached: [
    { ref: 'T-1', title: 'Prepare the product demo' },
    { ref: 'T-205', title: null },
  ],
} as unknown as Note;

beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  entity.isPlaceholderData = false;
  requests.length = 0;
});
afterEach(cleanup);

describe.each([
  ['hover card', NoteHoverCard],
  ['peek', NotePeek],
])('the note %s (WK2b D9)', (_name, Component) => {
  it('shows a loading line first', () => {
    render(<Component refId="N-4" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
  });

  it('waits for the full page while only a tree or recent-list row is cached (M3)', () => {
    // A cached list row is the entity query's placeholder: no space, breadcrumbs or attached refs.
    entity.data = { key: 'N-4', ref: 'N-4', title: 'Pricing page copy', rank: 'b', child_count: 0 };
    entity.isPlaceholderData = true;
    render(<Component refId="N-4" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
  });

  it('shows the error line when the read fails', () => {
    entity.isError = true;
    render(<Component refId="N-4" />);
    expect(screen.getByText(/could not load this page/i)).toBeTruthy();
  });

  it('shows the title, space with breadcrumbs, owner, edited time and attached refs', () => {
    entity.data = NOTE;
    render(<Component refId="N-4" />);
    expect(screen.getByText('Pricing page copy')).toBeTruthy();
    expect(screen.getByText('Product › Roadmap › Q4 plan')).toBeTruthy();
    expect(screen.getByText(/Maya Lind/)).toBeTruthy();
    expect(screen.getByText(/Edited/).textContent).toMatch(/Oct 23, 2026/);
    expect(screen.getAllByTestId('chip').map((c) => c.textContent)).toEqual([
      'T-1 Prepare the product demo',
      'T-205',
    ]);
  });

  it('names another owner from the directory', () => {
    entity.data = { ...NOTE, owner_id: 'u-tom' };
    render(<Component refId="N-4" />);
    expect(screen.getByText('Tom Becker')).toBeTruthy();
    expect(screen.queryByText(/Teammate/)).toBeNull();
    expect(screen.queryByText(/Maya Lind/)).toBeNull();
  });

  it('shows the SDK wording for an owner the caller cannot see, not the id', () => {
    entity.data = { ...NOTE, owner_id: 'u-hidden' };
    render(<Component refId="N-4" />);
    expect(screen.getByText('Unknown person')).toBeTruthy();
    expect(screen.queryByText(/u-hidden/)).toBeNull();
  });

  it('reads only the entity: no content request, no body', () => {
    entity.data = NOTE;
    render(<Component refId="N-4" />);
    expect(requests).toEqual(['N-4']);
    expect(screen.queryByRole('textbox')).toBeNull();
  });

  it('omits the attached row when nothing is attached', () => {
    entity.data = { ...NOTE, attached: [], breadcrumbs: [] };
    render(<Component refId="N-4" />);
    expect(screen.queryAllByTestId('chip')).toHaveLength(0);
    expect(screen.getByText('Product')).toBeTruthy();
  });
});
