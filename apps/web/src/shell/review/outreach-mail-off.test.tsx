import { cleanup, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { resetMockMail } from '@/mocks/mail';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { seedMockMailProposals } from '@/mocks/review';
import { posts, renderDetail, setupReviewTests } from './detail-test-support';

setupReviewTests();
beforeEach(() => {
  sessionStorage.clear();
  resetMockMail();
  seedMockMailProposals();
});
afterEach(() => {
  cleanup();
  resetMockPlugins();
});

describe('review of outreach.send with Mail off (PL7)', () => {
  it.each(['disabled', 'maintenance', 'purged'] as const)(
    'shows plain text, no card and no actions while Mail is %s',
    async (state) => {
      setMockPluginState('mail', state);
      await renderDetail('PC-48');
      expect(await screen.findByText('Mail is not available')).toBeVisible();
      await waitFor(() => {
        expect(screen.queryByRole('region', { name: 'Send email to Ravi Menon' })).toBeNull();
      });
      expect(screen.queryByRole('group', { name: 'Proposal actions' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Send from my Gmail' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Reject' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Approve' })).toBeNull();
      expect(posts()).toEqual([]);
    },
  );

  it('still shows the card with its actions while Mail is enabled', async () => {
    await renderDetail('PC-48');
    expect(await screen.findByRole('region', { name: 'Send email to Ravi Menon' })).toBeVisible();
    expect(screen.queryByText('Mail is not available')).toBeNull();
  });
});
