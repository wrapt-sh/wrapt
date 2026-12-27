import { cleanup, render, screen } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { boardItem, itemId } from '../test-support';

const entity: {
  data: unknown;
  isError: boolean;
  isPending: boolean;
  fetchStatus: string;
} = { data: undefined, isError: false, isPending: false, fetchStatus: 'idle' };
const DIRECTORY: Record<string, string> = { 'u-maya': 'Maya Lind' };

vi.mock('@/shell/sdk', () => ({
  useEntity: () => entity,
  entityQuery: () => undefined,
  PersonName: ({ userId }: { userId: string }): ReactNode => (
    <span>{DIRECTORY[userId] ?? 'Unknown person'}</span>
  ),
}));

const { RefCard } = await import('../items/RefCard');

const rect = { x: 0, y: 0, w: 280, h: 92, r: 0 };
const view = (ref: string) => ({
  item: boardItem({
    t: 'ref_card',
    id: itemId(1),
    d: { ref, title: 'Stored title' },
  }),
  rect,
  selected: false,
  editing: false,
});

beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  entity.isPending = false;
  entity.fetchStatus = 'idle';
});
afterEach(cleanup);

describe('the Wrapt card (BD4 T4)', () => {
  it('shows a task with its key, live title, owner name, type, status and priority', () => {
    entity.data = {
      version: 1,
      title: 'Fix checkout',
      status: 'in_progress',
      priority: 'high',
      assignee_id: 'u-maya',
      type: 'bug',
    };
    const { container } = render(<RefCard {...view('T-205')} />);
    expect(screen.getByText('T-205')).toBeTruthy();
    expect(screen.getByText('Fix checkout')).toBeTruthy();
    expect(screen.getByText('Maya Lind')).toBeTruthy();
    expect(screen.getByText('bug')).toBeTruthy();
    expect(screen.getByText('In progress')).toBeTruthy();
    expect(screen.getByText('High')).toBeTruthy();
    expect(container.querySelector('.bi.bi-ref')?.getAttribute('data-type')).toBe('ref_card');
    // The live title replaced the stored one, and no raw id is shown.
    expect(document.body.textContent).not.toContain('Stored title');
    expect(document.body.textContent).not.toContain('u-maya');
  });

  it.each([
    ['N-12', 'Note'],
    ['M-3', 'Meeting'],
    ['TH-4', 'Thread'],
    ['C-5', 'Company'],
    ['D-6', 'Deal'],
    ['AB-7', 'A/B test'],
  ])('shows %s with its title and type', (ref, type) => {
    entity.data = { version: 1, title: `Title of ${ref}` };
    render(<RefCard {...view(ref)} />);
    expect(screen.getByText(`Title of ${ref}`)).toBeTruthy();
    expect(screen.getByText(type)).toBeTruthy();
  });

  it('says Unavailable for a denied entity, without the stored title or the key', () => {
    entity.isError = true;
    render(<RefCard {...view('T-205')} />);
    expect(screen.getByText('Unavailable')).toBeTruthy();
    expect(document.body.textContent).not.toContain('Stored title');
    expect(document.body.textContent).not.toContain('T-205');
  });

  it('does not show the stored title while the entity is loading', () => {
    entity.fetchStatus = 'fetching';
    entity.isPending = true;
    render(<RefCard {...view('T-205')} />);
    expect(screen.getByText('Loading…')).toBeTruthy();
    expect(document.body.textContent).not.toContain('Stored title');
  });

  it('treats an entity that cannot be queried (unknown or gated prefix) as unavailable', () => {
    entity.isPending = true;
    entity.fetchStatus = 'idle';
    render(<RefCard {...view('X-1')} />);
    expect(screen.getByText('Unavailable')).toBeTruthy();
  });

  it('follows revocation: readable, then denied even though data is still cached', () => {
    entity.data = { version: 1, title: 'Fix checkout' };
    const { rerender } = render(<RefCard {...view('T-205')} />);
    expect(screen.getByText('Fix checkout')).toBeTruthy();
    entity.isError = true;
    rerender(<RefCard {...view('T-205')} />);
    expect(screen.queryByText('Fix checkout')).toBeNull();
    expect(screen.getByText('Unavailable')).toBeTruthy();
  });
});
