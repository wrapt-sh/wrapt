import { cleanup, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { BoardRecord } from './types';

const entity: { data: unknown; isError: boolean; isPlaceholderData: boolean } = {
  data: undefined,
  isError: false,
  isPlaceholderData: false,
};
const DIRECTORY: Record<string, string> = { 'u-maya': 'Maya Lind', 'u-tom': 'Tom Becker' };

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: () => entity,
  PersonName: ({ userId }: { userId: string }): ReactNode => (
    <span>{DIRECTORY[userId] ?? 'Unknown person'}</span>
  ),
}));

const { BoardHoverCard, BoardPeek } = await import('./refs');

const BOARD = {
  id: '0198f0c0-0000-7000-8000-000000000007',
  key: 'B-7',
  ref: 'B-7',
  version: 4,
  title: 'Sprint 41 retro',
  owner_id: 'u-maya',
  updated_at: '2026-10-23T09:00:00Z',
  item_count: 27,
} as unknown as BoardRecord;

beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  entity.isPlaceholderData = false;
});
afterEach(cleanup);

describe.each([
  ['hover card', BoardHoverCard],
  ['peek', BoardPeek],
])('the board %s (BD3 T7)', (_name, Component) => {
  it('shows a loading line first', () => {
    render(<Component refId="B-7" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
  });

  it('waits for the full board while only a list row is cached', () => {
    entity.data = BOARD;
    entity.isPlaceholderData = true;
    render(<Component refId="B-7" />);
    expect(screen.getByText('Loading…')).toBeTruthy();
  });

  it('shows the error line when the read fails', () => {
    entity.isError = true;
    render(<Component refId="B-7" />);
    expect(screen.getByText(/could not load this board/i)).toBeTruthy();
  });

  it('shows the title, the owner by name, the edited time and the item count', () => {
    entity.data = BOARD;
    render(<Component refId="B-7" />);
    expect(screen.getByText('Sprint 41 retro')).toBeTruthy();
    expect(screen.getByText('Maya Lind')).toBeTruthy();
    expect(screen.getByText(/Edited/)).toBeTruthy();
    expect(screen.getByText('27 items')).toBeTruthy();
    expect(document.body.textContent).not.toContain('u-maya');
  });

  it('says "1 item" for a board with one', () => {
    entity.data = { ...BOARD, item_count: 1 };
    render(<Component refId="B-7" />);
    expect(screen.getByText('1 item')).toBeTruthy();
  });

  it('names another owner, and an owner the caller cannot see by the SDK wording', () => {
    entity.data = { ...BOARD, owner_id: 'u-tom' };
    const first = render(<Component refId="B-7" />);
    expect(screen.getByText('Tom Becker')).toBeTruthy();
    first.unmount();
    entity.data = { ...BOARD, owner_id: 'u-hidden' };
    render(<Component refId="B-7" />);
    expect(screen.getByText('Unknown person')).toBeTruthy();
  });
});

describe('the hover card thumbnail (BRD-FR-05)', () => {
  it('shows the board picture above the title when the board has a thumbnail', () => {
    entity.data = { ...BOARD, thumbnail_file_id: 'f-thumb-1' };
    const { container } = render(<BoardHoverCard refId="B-7" />);
    const image = container.querySelector('img');
    expect(image?.getAttribute('src')).toBe('/api/v1/files/f-thumb-1/content');
    const title = screen.getByText('Sprint 41 retro');
    expect(
      image && title.compareDocumentPosition(image) & Node.DOCUMENT_POSITION_PRECEDING,
    ).toBeTruthy();
  });

  it('shows no picture for a board without one, and the peek never has it', () => {
    entity.data = { ...BOARD, thumbnail_file_id: null };
    const { container, unmount } = render(<BoardHoverCard refId="B-7" />);
    expect(container.querySelector('img')).toBeNull();
    unmount();
    entity.data = { ...BOARD, thumbnail_file_id: 'f-thumb-1' };
    const peek = render(<BoardPeek refId="B-7" />);
    expect(peek.container.querySelector('img')).toBeNull();
  });
});
