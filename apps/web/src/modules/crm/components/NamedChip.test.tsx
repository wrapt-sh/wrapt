import { render } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({ entities: [] as string[] }));

// The entity lookup and the chip are recorded stubs: a lookup of a real ref is visible.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: (ref: string) => {
    mocks.entities.push(ref);
    return { data: undefined };
  },
  EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
    <a href={`/entity/${refId}`}>{title ?? refId}</a>
  ),
}));

const { NamedChip } = await import('./NamedChip');

beforeEach(() => {
  mocks.entities = [];
});

describe('NamedChip lookups', () => {
  it('requests no entity when the caller passed the title', () => {
    render(<NamedChip refId="T-3" title="Follow up" />);
    expect(mocks.entities.filter((ref) => ref !== '')).toEqual([]);
  });

  it('requests the entity when no title was passed', () => {
    render(<NamedChip refId="T-3" />);
    expect(mocks.entities.filter((ref) => ref !== '')).toEqual(['T-3']);
  });
});
