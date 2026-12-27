import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { raiseMockItem } from '@/mocks/inbox';
import { seedMockEventProposal } from '@/mocks/review';
import { runAxe } from '../axe';
import { open, setupWebWorld } from './harness';

setupWebWorld();

const TITLE =
  'Goal "Viewed pricing" is far below its usual level on Fictional site (0 against about 24)';

describe('Web Inbox renderer (B7)', () => {
  it('web.tracking_anomaly offers the Events tab', async () => {
    const maya = MOCK_USERS[0]?.user.id;
    if (!maya) throw new Error('fixture user missing');
    raiseMockItem(maya, {
      type_id: 'web.tracking_anomaly',
      class: 'alert',
      severity: 'warn',
      lifecycle: 'event',
      title: TITLE,
      body_md: '',
      subject_ref: null,
      source_ref: 'property:shop',
      primary_action: 'open',
      dedupe_key: 'tracking:acme-web:goal:viewed_pricing',
      actor_kind: 'system',
      actor_user_id: null,
    });
    const view = await open('/inbox');
    const found = (await screen.findByText(TITLE)).closest(
      '[role="gridcell"], li, tr, [data-item]',
    );
    if (!(found instanceof HTMLElement)) throw new Error('no cell for the item');
    expect(await within(found).findByRole('link', { name: 'Open events' })).toHaveAttribute(
      'href',
      '/web?property=shop&tab=events',
    );
    expect(await runAxe(view.container)).toEqual([]);
  });
});

describe('web.event_definition proposal renderer (DT6b W)', () => {
  it('shows the event that web.define_event would define', async () => {
    seedMockEventProposal(30, 'web.event_definition');
    const view = await open('/inbox/review?item=PC-30');
    const detail = within(await screen.findByRole('region', { name: 'Proposal detail' }));
    const frame = within(await detail.findByRole('region', { name: 'New event definition' }));
    const fields = within(frame.getByRole('list', { name: 'New event definition fields' }));
    expect(fields.getByText('invite_sent')).toBeVisible();
    expect(fields.getByText('seats: number')).toBeVisible();
    expect(await runAxe(view.container)).toEqual([]);
  });
});
