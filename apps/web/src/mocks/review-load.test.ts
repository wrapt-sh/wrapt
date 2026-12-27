import { describe, expect, it, vi } from 'vitest';

describe('review mock module loading', () => {
  it('loading the module leaves an already seeded Inbox untouched (journeys start the worker lazily)', async () => {
    vi.resetModules();
    const inbox = await import('./inbox');
    const { MOCK_USERS } = await import('./fixtures');
    const maya = MOCK_USERS[0]?.user.id ?? '';
    inbox.resetMockInbox();
    inbox.mockInbox.items.get(maya)?.clear();
    await import('./review');
    expect([...(inbox.mockInbox.items.get(maya)?.values() ?? [])]).toEqual([]);
    const { resetMockReview } = await import('./review');
    resetMockReview();
    expect(
      [...(inbox.mockInbox.items.get(maya)?.values() ?? [])].map((item) => item.source_ref),
    ).toContain('PC-2');
  });
});
