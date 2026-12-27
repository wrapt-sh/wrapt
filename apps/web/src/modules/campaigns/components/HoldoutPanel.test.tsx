import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ERROR_MESSAGE } from '../model';
import type { Experiment } from '../types';
import { makeWorld, problem, renderPage, serveWorld } from './page-test-kit';
import { installServer, makeCampaign, notify, requestsTo, seen } from './test-kit';

const mocks = vi.hoisted(() => ({ ab: true }));

// The install state of A/B Tests (PL7): the SDK hook answers from the test.
vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return {
    ...kit.pageSdkMock(await importOriginal<Record<string, unknown>>()),
    usePluginEnabled: (plugin: string) => (plugin === 'ab-tests' ? mocks.ab : true),
  };
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { HoldoutPanel } = await import('./HoldoutPanel');

installServer();
beforeEach(() => {
  mocks.ab = true;
});
afterEach(cleanup);

const URL = '/api/v1/campaigns/MC-1/experiment';
const SET = '/api/v1/campaigns/MC-1:setExperiment';
const EMPTY: Experiment = { ab: null, holdout: null, lift: null, lift_unavailable: null };
const AB = { key: 'AB-13', title: 'Report generation', status: 'running', url: '/ab/AB-13' };
const LIFT = {
  metric: 'Activation',
  variant: 'B',
  relative_lift: 0.09,
  ci_low: -0.02,
  ci_high: 0.2,
  level: 0.95 as const,
  interim: false,
  label: 'causal' as const,
};
const HOLDOUT = { audience: 'Free users', size_pct: 10, duration_days: 30, note: null };

/** The experiment read is answered from `state`; a POST :setExperiment replaces it (or answers `onPut`). */
function show(
  state: Experiment,
  over: {
    editable?: boolean;
    status?: 'live' | 'closed';
    onPut?: () => ReturnType<typeof problem>;
  } = {},
) {
  const world = makeWorld({
    campaign: makeCampaign('MC-1', { status: over.status ?? 'live', audience: 'Developers' }),
  });
  let current = state;
  serveWorld(world, (request) => {
    if (request.path === URL && request.method === 'GET') return { body: current };
    if (request.path !== SET) return undefined;
    if (over.onPut) return over.onPut();
    const body = request.body as { ab_key: string | null; holdout: Experiment['holdout'] };
    current = {
      ab: body.ab_key === null ? null : { ...AB, key: body.ab_key },
      holdout: body.holdout,
      lift: body.ab_key === null ? null : LIFT,
      lift_unavailable: null,
    };
    return { body: current };
  });
  renderPage(() => (
    <HoldoutPanel
      campaign={world.campaign}
      editable={over.editable ?? world.campaign.status !== 'closed'}
    />
  ));
  return world;
}

describe('HoldoutPanel empty state', () => {
  it('offers to link an A/B test or define a holdout', async () => {
    show(EMPTY);
    const panel = await screen.findByRole('region', { name: 'Holdout or A/B test' });
    expect(await within(panel).findByText(/No holdout yet/)).toBeInTheDocument();
    expect(within(panel).getByRole('button', { name: 'Link A/B test' })).toBeInTheDocument();
    expect(within(panel).getByRole('button', { name: 'Define holdout' })).toBeInTheDocument();
    expect(within(panel).queryByText('Causal')).toBeNull();
  });

  it('has no controls for a reader and none for a closed campaign', async () => {
    show(EMPTY, { editable: false });
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Link A/B test' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Define holdout' })).toBeNull();
    cleanup();
    show(EMPTY, { status: 'closed' });
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Define holdout' })).toBeNull();
  });

  it('treats a hidden test (ab null) with no holdout as empty', async () => {
    show({ ab: null, holdout: null, lift: LIFT, lift_unavailable: null });
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
    expect(screen.queryByText('Causal')).toBeNull();
  });
});

describe('HoldoutPanel linked state', () => {
  it('shows the test chip, its status and the causal lift with the 95% interval', async () => {
    show({ ab: AB, holdout: null, lift: LIFT, lift_unavailable: null });
    const panel = await screen.findByRole('region', { name: 'Holdout or A/B test' });
    expect(await within(panel).findByText('AB-13 Report generation')).toBeInTheDocument();
    expect(within(panel).getByText('running')).toBeInTheDocument();
    expect(within(panel).getByText('Causal')).toBeInTheDocument();
    expect(within(panel).getByText('+9.0%')).toBeInTheDocument();
    expect(within(panel).getByText('95% interval −2.0% to +20.0%')).toBeInTheDocument();
    expect(within(panel).getByRole('button', { name: 'Unlink A/B test' })).toBeInTheDocument();
  });

  it('says there is no lift yet when the test has none', async () => {
    show({ ab: AB, holdout: null, lift: null, lift_unavailable: 'no_results' });
    expect(await screen.findByText(/No lift yet/)).toBeInTheDocument();
    expect(screen.queryByText('Causal')).toBeNull();
  });

  it('labels an interim lift as interim', async () => {
    show({ ab: AB, holdout: null, lift: { ...LIFT, interim: true }, lift_unavailable: null });
    const panel = await screen.findByRole('region', { name: 'Holdout or A/B test' });
    expect(await within(panel).findByText('Interim')).toBeInTheDocument();
    expect(within(panel).getByText('+9.0%')).toBeInTheDocument();
  });

  it('does not label a decision-grade lift as interim', async () => {
    show({ ab: AB, holdout: null, lift: LIFT, lift_unavailable: null });
    expect(await screen.findByText('Causal')).toBeInTheDocument();
    expect(screen.queryByText('Interim')).toBeNull();
  });

  it.each([
    ['srm', /sample ratio mismatch/i],
    ['multiple_treatments', /more than one treatment/i],
    ['no_primary_metric', /no primary metric/i],
  ] as const)('says why the lift is withheld: %s', async (reason, words) => {
    show({ ab: AB, holdout: null, lift: null, lift_unavailable: reason });
    expect(await screen.findByText(words)).toBeInTheDocument();
    expect(screen.queryByText(/not produced a result/)).toBeNull();
    expect(screen.queryByText('Causal')).toBeNull();
  });

  it('shows a holdout with its summary', async () => {
    show({
      ab: null,
      holdout: { ...HOLDOUT, note: 'Random' },
      lift: null,
      lift_unavailable: null,
    });
    expect(
      await screen.findByText('Free users · 10% held out for 30 days · Random'),
    ).toBeInTheDocument();
    expect(screen.getByText('Holdout')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Remove holdout' })).toBeInTheDocument();
  });

  it('hides unlink and remove from a reader', async () => {
    show({ ab: AB, holdout: null, lift: LIFT, lift_unavailable: null }, { editable: false });
    expect(await screen.findByText('Causal')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Unlink A/B test' })).toBeNull();
  });

  it('clears with both fields null and the campaign version in If-Match', async () => {
    show({ ab: AB, holdout: null, lift: LIFT, lift_unavailable: null });
    await userEvent.click(await screen.findByRole('button', { name: 'Unlink A/B test' }));
    await waitFor(() => {
      expect(requestsTo('POST', SET)).toHaveLength(1);
    });
    const sent = requestsTo('POST', SET)[0];
    expect(sent?.body).toEqual({ ab_key: null, holdout: null });
    expect(sent?.headers.get('If-Match')).toBe('"1"');
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
  });
});

describe('HoldoutPanel link a test', () => {
  it('links the typed key, upper-cased', async () => {
    show(EMPTY);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Link A/B test' }));
    await user.type(screen.getByLabelText('A/B test key'), 'ab-13');
    await user.click(screen.getByRole('button', { name: 'Link' }));
    await waitFor(() => {
      expect(requestsTo('POST', SET)).toHaveLength(1);
    });
    expect(requestsTo('POST', SET)[0]?.body).toEqual({ ab_key: 'AB-13', holdout: null });
    expect(await screen.findByText('Causal')).toBeInTheDocument();
  });

  it('sends nothing for a key that is not AB-n', async () => {
    show(EMPTY);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Link A/B test' }));
    await user.type(screen.getByLabelText('A/B test key'), 'T-4');
    await user.click(screen.getByRole('button', { name: 'Link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Enter a test key like AB-13.');
    expect(requestsTo('POST', SET)).toHaveLength(0);
  });

  it('shows an unknown test inline and keeps the form', async () => {
    show(EMPTY, { onPut: () => problem(422, 'campaigns.unknown_experiment') });
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Link A/B test' }));
    await user.type(screen.getByLabelText('A/B test key'), 'AB-999');
    await user.click(screen.getByRole('button', { name: 'Link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      ERROR_MESSAGE['campaigns.unknown_experiment'] ?? '',
    );
    expect(screen.getByLabelText('A/B test key')).toBeInTheDocument();
  });

  it('cancels back to the empty state', async () => {
    show(EMPTY);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Link A/B test' }));
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByLabelText('A/B test key')).toBeNull();
    expect(screen.getByRole('button', { name: 'Link A/B test' })).toBeInTheDocument();
  });
});

describe('HoldoutPanel define a holdout', () => {
  it('opens on the defaults and saves what was typed', async () => {
    show(EMPTY);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Define holdout' }));
    expect(screen.getByLabelText('Audience')).toHaveValue('Developers');
    expect(screen.getByLabelText('Size')).toHaveValue(10);
    expect(screen.getByLabelText('Duration')).toHaveValue(30);
    await user.clear(screen.getByLabelText('Audience'));
    await user.type(screen.getByLabelText('Audience'), 'Free users');
    await user.type(screen.getByLabelText('Note'), 'Random');
    await user.click(screen.getByRole('button', { name: 'Save holdout' }));
    await waitFor(() => {
      expect(requestsTo('POST', SET)).toHaveLength(1);
    });
    expect(requestsTo('POST', SET)[0]?.body).toEqual({
      ab_key: null,
      holdout: { audience: 'Free users', size_pct: 10, duration_days: 30, note: 'Random' },
    });
    expect(
      await screen.findByText('Free users · 10% held out for 30 days · Random'),
    ).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Save holdout' })).toBeNull();
  });

  it('refuses out-of-range values without sending', async () => {
    show(EMPTY);
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Define holdout' }));
    await user.clear(screen.getByLabelText('Size'));
    await user.type(screen.getByLabelText('Size'), '60');
    await user.click(screen.getByRole('button', { name: 'Save holdout' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Size is a whole number of percent from 1 to 50.',
    );
    expect(requestsTo('POST', SET)).toHaveLength(0);
  });

  it('shows a version conflict inline', async () => {
    show(EMPTY, { onPut: () => problem(412, 'version_conflict') });
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Define holdout' }));
    await user.click(screen.getByRole('button', { name: 'Save holdout' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This campaign changed while you were editing. Its latest version is loaded; try again.',
    );
  });

  it('shows the read-only toast on a 403', async () => {
    show(EMPTY, { onPut: () => problem(403, 'forbidden') });
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Define holdout' }));
    await user.click(screen.getByRole('button', { name: 'Save holdout' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalled();
    });
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'You can view this campaign but not change it.',
    );
  });
});

describe('HoldoutPanel read failure', () => {
  it('offers a retry when the read fails', async () => {
    const world = makeWorld({ campaign: makeCampaign('MC-1') });
    serveWorld(world, (request) => (request.path === URL ? problem(500, 'internal') : undefined));
    renderPage(() => <HoldoutPanel campaign={world.campaign} editable />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the holdout.');
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument();
  });
});

describe('HoldoutPanel with A/B Tests off (PL7)', () => {
  it('hides the link action and keeps the holdout one', async () => {
    mocks.ab = false;
    show(EMPTY);
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Link A/B test' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Define holdout' })).toBeInTheDocument();
  });

  it('shows a holdout without the test, the lift or the withheld-lift line', async () => {
    mocks.ab = false;
    show({ ab: AB, holdout: HOLDOUT, lift: LIFT, lift_unavailable: null });
    expect(await screen.findByText('Free users · 10% held out for 30 days')).toBeInTheDocument();
    expect(screen.queryByText('AB-13 Report generation')).toBeNull();
    expect(screen.queryByText('Causal')).toBeNull();
    expect(screen.queryByText(/No lift yet/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Unlink A/B test' })).toBeNull();
  });

  it('treats a test with no holdout as empty', async () => {
    mocks.ab = false;
    show({ ab: AB, holdout: null, lift: LIFT, lift_unavailable: null });
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
    expect(screen.queryByText('Causal')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Link A/B test' })).toBeNull();
  });

  it('asks nothing of /api/v1/ab', async () => {
    mocks.ab = false;
    show(EMPTY);
    expect(await screen.findByText(/No holdout yet/)).toBeInTheDocument();
    expect(seen.filter((r) => r.path.startsWith('/api/v1/ab'))).toHaveLength(0);
  });
});
