import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { problem } from '@/mocks/http';
import { raiseMockItem } from '@/mocks/inbox';
import { seedMockEventProposal } from '@/mocks/review';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

describe('Admin ingestion health (DT6b I4/I5, PA-FR-55)', { timeout: 20_000 }, () => {
  const section = async () =>
    within(await screen.findByRole('region', { name: 'Ingestion health' }));

  it('shows the counters of the namespace for an administrator', async () => {
    const { router } = await open('/admin/product.product');
    expect(router.state.location.pathname).toBe('/admin/product.product');
    const s = await section();
    expect(await s.findByRole('group', { name: 'Received' })).toHaveTextContent('431,200');
    expect(s.getByRole('group', { name: 'Accepted' })).toHaveTextContent('428,900');
    expect(s.getByRole('group', { name: 'Events per second' })).toHaveTextContent('4.8');
    expect(s.getByRole('group', { name: 'Violation rate' })).toHaveTextContent('0.04%');
    expect(s.getByRole('group', { name: 'Late events' })).toHaveTextContent('2,100');
    expect(s.getByRole('group', { name: 'Duplicate rate' })).toHaveTextContent('0.03%');
    const rejected = within(await screen.findByRole('region', { name: 'Rejected' }));
    expect(rejected.getByRole('row', { name: /missing_event/ })).toHaveTextContent('1,460');
    const dropped = within(screen.getByRole('region', { name: 'Dropped' }));
    expect(dropped.getByText('consent_not_granted')).toBeVisible();
    const violations = within(screen.getByRole('region', { name: 'Registry violations' }));
    expect(violations.getByText('type_mismatch:plan')).toBeVisible();
    const sdk = within(screen.getByRole('region', { name: 'SDK versions' }));
    expect(sdk.getByRole('row', { name: /web-sdk 1\.4\.0/ })).toHaveTextContent('371,000');
  });

  it('changes the window', async () => {
    const user = userEvent.setup();
    const hours: (string | null)[] = [];
    server.use(
      http.get('/api/v1/analytics/health', ({ request }) => {
        hours.push(new URL(request.url).searchParams.get('hours'));
        return HttpResponse.json({
          namespace: 'acme',
          from: '2026-10-22T12:00:00Z',
          to: '2026-10-29T12:00:00Z',
          hours: 168,
          events_per_second: 1,
          received: 1,
          accepted: 1,
          rejected: [],
          dropped: [],
          violations: [],
          pii_removals: [],
          rate_limited: 0,
          late_events: 0,
          sdk_versions: [],
        });
      }),
    );
    await open('/admin/product.product');
    const s = await section();
    await s.findByRole('group', { name: 'Received' });
    await user.click(s.getByRole('combobox', { name: 'Window' }));
    await user.click(await screen.findByRole('option', { name: 'Last 7 days' }));
    await s.findByText('Nothing was rejected.');
    expect(hours).toContain('168');
  });

  it('shows an alert when the health cannot be read', async () => {
    server.use(http.get('/api/v1/analytics/health', () => problem(500, 'internal', 'Boom')));
    await open('/admin/product.product');
    expect(await screen.findByText('The ingestion health could not be loaded.')).toBeVisible();
  });

  it('says the analytics storage is not set up on a 503, at once', async () => {
    let calls = 0;
    server.use(
      http.get('/api/v1/analytics/health', () => {
        calls += 1;
        return problem(503, 'service_unavailable', 'Service unavailable');
      }),
    );
    await open('/admin/product.product');
    expect(await screen.findByText("Analytics storage isn't set up on this server")).toBeVisible();
    expect(screen.queryByText('Loading')).toBeNull();
    expect(calls).toBe(1);
  });

  it('is not offered to members', async () => {
    await open('/admin/product.product', { user: 1 });
    expect(screen.queryByRole('region', { name: 'Ingestion health' })).toBeNull();
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await open('/admin/product.product');
    const s = await section();
    await s.findByRole('group', { name: 'Received' });
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Product Inbox renderer and proposal preview (DT6b I5)', { timeout: 20_000 }, () => {
  it('product.tracking_degraded offers the event in the Catalog', async () => {
    const maya = MOCK_USERS[0]?.user.id;
    if (!maya) throw new Error('fixture user missing');
    const title =
      'Event signup_completed is far below its usual level in acme (3 against about 80)';
    raiseMockItem(maya, {
      type_id: 'product.tracking_degraded',
      class: 'alert',
      severity: 'warn',
      lifecycle: 'event',
      title,
      body_md: '',
      subject_ref: null,
      source_ref: 'event:acme:signup_completed',
      primary_action: 'open',
      dedupe_key: 'tracking:acme:signup_completed:volume',
      actor_kind: 'system',
      actor_user_id: null,
    });
    const view = await open('/inbox');
    const found = (await screen.findByText(title)).closest(
      '[role="gridcell"], li, tr, [data-item]',
    );
    if (!(found instanceof HTMLElement)) throw new Error('no cell for the item');
    expect(await within(found).findByRole('link', { name: 'Open event' })).toHaveAttribute(
      'href',
      '/product/catalog?event=acme%2Fsignup_completed',
    );
    expect(await runAxe(view.container)).toEqual([]);
  });

  it('product.event_definition shows the event that would be defined', async () => {
    seedMockEventProposal();
    const view = await open('/inbox/review?item=PC-30');
    const detail = within(await screen.findByRole('region', { name: 'Proposal detail' }));
    const frame = within(await detail.findByRole('region', { name: 'New event definition' }));
    expect(frame.getByText('New event definition')).toBeVisible();
    const fields = within(frame.getByRole('list', { name: 'New event definition fields' }));
    expect(fields.getByText('invite_sent')).toBeVisible();
    expect(fields.getByText('A member invited a colleague.')).toBeVisible();
    expect(fields.getByText('channel: string (required)')).toBeVisible();
    expect(fields.getByText('seats: number')).toBeVisible();
    expect(await runAxe(view.container)).toEqual([]);
  });
});
