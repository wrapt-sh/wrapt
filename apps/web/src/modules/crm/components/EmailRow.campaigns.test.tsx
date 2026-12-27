import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TimelineItem } from '../types';
import { EmailRow } from './CompanyTimeline';

const mocks = vi.hoisted(() => ({ campaigns: true }));

// The install state of Campaigns (PL7): the SDK hook answers from the test.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'campaigns' ? mocks.campaigns : true),
}));

beforeEach(() => {
  mocks.campaigns = true;
});

const partnerEmail = {
  kind: 'email.sent',
  occurred_at: '2026-11-20T10:00:00Z',
  payload: {
    sender: { user_key: 'tom', name: 'Tom Becker' },
    subject: 'Partnership',
    source: {
      kind: 'campaign_partner',
      ref: 'partner-1',
      label: 'Birch Studio',
      campaign_ref: 'MC-4',
    },
  },
} as TimelineItem;

describe('The campaign-partner source of an email with Campaigns off (PL7)', () => {
  it('links the partner to its campaign while the plugin is enabled', () => {
    render(<EmailRow item={partnerEmail} />);
    expect(screen.getByRole('link', { name: 'Birch Studio' })).toHaveAttribute(
      'href',
      '/campaigns/MC-4?tab=partners&partner=partner-1',
    );
  });

  it('shows the partner name as plain text while the plugin is not enabled', () => {
    mocks.campaigns = false;
    render(<EmailRow item={partnerEmail} />);
    expect(screen.getByText(/Birch Studio/)).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
  });
});
