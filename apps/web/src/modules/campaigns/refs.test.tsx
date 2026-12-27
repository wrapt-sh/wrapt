import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Campaign } from './types';

const entity: { data: unknown; isError: boolean; isPlaceholderData: boolean } = {
  data: undefined,
  isError: false,
  isPlaceholderData: false,
};

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useEntity: () => entity,
}));
const { CampaignChipIcon, CampaignHoverCard } = await import('./refs');

const CAMPAIGN = {
  key: 'MC-2',
  name: 'LinkedIn ads: pilot program',
  status: 'live',
  type: 'paid_ads',
  owner: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
  start: '2026-10-06',
  end: '2026-11-20',
  spend_total: { amount_minor: 278000, currency: 'USD' },
} as unknown as Campaign;

beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  entity.isPlaceholderData = false;
});
afterEach(cleanup);

describe('the campaign chip glyph', () => {
  it.each([
    ['draft', 'Draft'],
    ['planned', 'Planned'],
    ['live', 'Live'],
    ['paused', 'Paused'],
    ['stopped', 'Stopped'],
    ['completed', 'Completed'],
    ['measuring', 'Measuring'],
    ['closed', 'Closed'],
    [null, 'Draft'],
    ['not-a-status', 'Draft'],
  ])('shows %s with the accessible name %s', (status, label) => {
    render(<CampaignChipIcon status={status} />);
    expect(screen.getByRole('img', { name: label })).toHaveAttribute('data-slot', 'status-glyph');
  });
});

describe.each([['hover card', CampaignHoverCard]])('the campaign %s', (_name, Component) => {
  it('shows a loading line first', () => {
    render(<Component refId="MC-2" />);
    expect(screen.getByRole('status')).toBeTruthy();
  });

  it('waits for the full campaign while only a list row is cached', () => {
    entity.data = CAMPAIGN;
    entity.isPlaceholderData = true;
    render(<Component refId="MC-2" />);
    expect(screen.getByRole('status')).toBeTruthy();
  });

  it('shows an error line when the read fails', () => {
    entity.isError = true;
    render(<Component refId="MC-2" />);
    expect(document.body.textContent).toMatch(/unavailable|could not load/i);
  });

  it('shows the name and key, the owner by name, the dates and the spend', () => {
    entity.data = CAMPAIGN;
    render(<Component refId="MC-2" />);
    expect(screen.getByText('LinkedIn ads: pilot program')).toBeTruthy();
    expect(screen.getByText('MC-2')).toBeTruthy();
    expect(screen.getByText('Sofia Reyes')).toBeTruthy();
    expect(screen.getByText('Oct 6 – Nov 20')).toBeTruthy();
    expect(screen.getByText('$2,780')).toBeTruthy();
    expect(screen.getByText('Live · Paid ads')).toBeTruthy();
    expect(document.body.textContent).not.toContain('u-sofia');
  });

  it('shows the single company-currency figure with its own currency', () => {
    entity.data = { ...CAMPAIGN, spend_total: { amount_minor: 278000, currency: 'EUR' } };
    render(<Component refId="MC-2" />);
    expect(screen.getByText('€2,780')).toBeTruthy();
  });

  it('shows a dash for a campaign with no spend, never a zero', () => {
    entity.data = { ...CAMPAIGN, spend_total: null };
    render(<Component refId="MC-2" />);
    expect(screen.getByText('–')).toBeTruthy();
    expect(document.body.textContent).not.toContain('$0');
  });
});
