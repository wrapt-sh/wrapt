import { cleanup, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  installServer,
  makeCampaign,
  notify,
  renderWithQuery,
  requestsTo,
  sdkMock,
  viewer,
} from './components/test-kit';
import type { AllowedAction, Campaign } from './types';

const entity: { data: unknown; isError: boolean; isPlaceholderData: boolean } = {
  data: undefined,
  isError: false,
  isPlaceholderData: false,
};

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...sdkMock(await importOriginal<Record<string, unknown>>()),
  useEntity: () => entity,
}));
vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tanstack/react-router')>()),
  Link: ({
    to,
    params,
    search,
    children,
    className,
  }: {
    to: string;
    params: { key: string };
    search?: { action?: string };
    children: ReactNode;
    className?: string;
  }) => (
    <a
      href={`${to.replace('$key', params.key)}${search?.action ? `?action=${search.action}` : ''}`}
      className={className}
    >
      {children}
    </a>
  ),
}));

const { CampaignPeek, goalLine } = await import('./peek');

installServer();
beforeEach(() => {
  entity.data = undefined;
  entity.isError = false;
  entity.isPlaceholderData = false;
});
afterEach(cleanup);

const GOAL = {
  version: 1,
  metric_key: 'signups',
  metric_name: 'Signups',
  metric_version: 1,
  model: 'last_touch',
  target: 1200,
  direction: 'up',
  due_date: '2026-11-20',
  window_days: 30,
  secondary: [],
  guardrails: [],
  set_by: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
  reason: null,
  set_at: '2026-10-02T09:00:00Z',
} as unknown as NonNullable<Campaign['goal']>;

const show = (over: Partial<Campaign> = {}, allowed: AllowedAction[] = []) => {
  entity.data = makeCampaign('MC-2', {
    name: 'LinkedIn ads: pilot program',
    spend_total: { amount_minor: 278000, currency: 'USD' },
    allowed_actions: allowed,
    ...over,
  });
  return renderWithQuery(<CampaignPeek refId="MC-2" />);
};

describe('the campaign peek', () => {
  it('shows a loading line, then an error line, under a heading', () => {
    const view = renderWithQuery(<CampaignPeek refId="MC-2" />);
    expect(screen.getByRole('status')).toBeTruthy();
    expect(screen.getByRole('heading', { level: 2 })).toBeTruthy();
    view.unmount();
    entity.isError = true;
    renderWithQuery(<CampaignPeek refId="MC-2" />);
    expect(screen.getByText('Could not load this campaign.')).toBeTruthy();
  });

  it('waits for the full campaign while only a list row is cached', () => {
    entity.data = makeCampaign('MC-2');
    entity.isPlaceholderData = true;
    renderWithQuery(<CampaignPeek refId="MC-2" />);
    expect(screen.getByRole('status')).toBeTruthy();
  });

  it('renders the header: name, key, status, type, owner by name, dates, budget and goal', () => {
    show({ goal: GOAL });
    expect(
      screen.getByRole('heading', { level: 2, name: 'LinkedIn ads: pilot program' }),
    ).toBeTruthy();
    expect(screen.getByText('MC-2')).toBeTruthy();
    expect(screen.getByText('Live')).toBeTruthy();
    expect(screen.getByText('Paid ads')).toBeTruthy();
    expect(screen.getByText('Sofia Reyes')).toBeTruthy();
    expect(screen.getByText('Oct 6 – Nov 20')).toBeTruthy();
    expect(screen.getByText('$2,780')).toBeTruthy();
    expect(screen.getByText(/of \$2,500/)).toBeTruthy();
    expect(screen.getByText(/Signups: higher is better, target 1,200 by Nov 20/)).toBeTruthy();
    expect(document.body.textContent).not.toContain('u-sofia');
  });

  it('shows a euro company spend as one figure, and null spend as a dash', () => {
    show({
      spend_total: { amount_minor: 278000, currency: 'EUR' },
      budget_planned: { amount_minor: 400000, currency: 'EUR' },
    });
    expect(screen.getByText('€2,780')).toBeTruthy();
    expect(screen.getByText(/of €4,000/)).toBeTruthy();
    cleanup();
    show({ spend_total: null });
    expect(screen.getByText('–')).toBeTruthy();
  });

  it('says so when there is no goal, and shows a dash for no spend', () => {
    show({ goal: null, spend_total: null });
    expect(screen.getByText('No goal set')).toBeTruthy();
    expect(screen.getByText('–')).toBeTruthy();
  });

  it('links to the campaign page', () => {
    show();
    expect(screen.getByRole('link', { name: 'Open campaign' })).toHaveAttribute(
      'href',
      '/campaigns/MC-2',
    );
  });

  it('offers the actions the campaign allows, and a stop that goes to the page dialog', () => {
    show({}, ['pause', 'stop', 'complete']);
    const group = screen.getByRole('group', { name: 'Campaign actions' });
    for (const name of ['Pause…', 'Stop…', 'Mark completed'])
      expect(group.textContent).toContain(name);
    expect(screen.getByRole('link', { name: 'Stop…' })).toHaveAttribute(
      'href',
      '/campaigns/MC-2?action=stop',
    );
    expect(screen.getByRole('button', { name: 'Mark completed' })).toBeTruthy();
  });

  it('runs a simple action at once and says so', async () => {
    show({ status: 'planned' }, ['launch']);
    await userEvent.setup().click(screen.getByRole('button', { name: 'Launch' }));
    await vi.waitFor(() => {
      expect(requestsTo('POST', '/api/v1/campaigns/MC-2:launch')).toHaveLength(1);
    });
    await vi.waitFor(() => {
      expect(notify).toHaveBeenCalledWith({ title: 'MC-2: Launch done' });
    });
  });

  it('shows no actions to someone who may not edit', () => {
    viewer.role = 'guest';
    show({}, ['pause', 'stop']);
    expect(screen.queryByRole('group', { name: 'Campaign actions' })).toBeNull();
    viewer.role = 'admin';
  });

  it('shows no actions on a closed campaign, and an admin reopen only on a stopped one', () => {
    show({ status: 'closed' }, ['correct_verdict']);
    expect(screen.queryByRole('link', { name: 'Reopen' })).toBeNull();
    expect(screen.queryByRole('group', { name: 'Campaign actions' })).toBeNull();
    cleanup();
    show({ status: 'stopped' }, ['reopen']);
    expect(screen.getByRole('link', { name: 'Reopen' })).toBeTruthy();
    cleanup();
    viewer.role = 'member';
    viewer.id = 'u-marcus';
    show({ status: 'stopped' }, ['reopen']);
    expect(screen.queryByRole('link', { name: 'Reopen' })).toBeNull();
    viewer.id = 'u-sofia';
    viewer.role = 'admin';
  });
});

describe('goalLine', () => {
  it('is undefined without a goal and reads a lower-is-better goal', () => {
    expect(goalLine({ goal: null })).toBeUndefined();
    expect(goalLine({ goal: { ...GOAL, direction: 'down', target: 5 } })).toMatch(
      /^Signups: lower is better, target 5 by Nov 20/,
    );
  });
});
