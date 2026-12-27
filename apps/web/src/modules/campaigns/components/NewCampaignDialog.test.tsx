import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  runAxe,
  TEMPLATES,
  installServer,
  makeCampaign,
  navigate,
  notify,
  renderWithQuery,
  requestsTo,
  respondWith,
  viewer,
  type Seen,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { NewCampaignDialog } = await import('./NewCampaignDialog');

installServer();
afterEach(cleanup);

const CREATE = '/api/v1/campaigns';
const created = makeCampaign('MC-9', { name: 'Spring launch', status: 'draft', version: 1 });

/** Templates for the cards, and the given answer for a create. */
function serve(
  create: (request: Seen) => { status?: number; body?: unknown } = () => ({
    status: 201,
    body: created,
  }),
  currency: () => { status?: number; body?: unknown } = () => ({
    body: { currency: 'USD', other_currency_rows: null },
  }),
) {
  respondWith((request) => {
    if (request.method === 'GET' && request.path.endsWith('/templates')) return { body: TEMPLATES };
    if (request.method === 'GET' && request.path === '/api/v1/campaigns/currency')
      return currency();
    if (request.method === 'POST' && request.path === CREATE) return create(request);
    if (request.method === 'PATCH') return { body: created };
    return { body: {} };
  });
}

function open(onOpenChange = vi.fn()) {
  const view = renderWithQuery(<NewCampaignDialog open onOpenChange={onOpenChange} />);
  return { ...view, onOpenChange };
}

const createBody = (): Record<string, unknown> =>
  requestsTo('POST', CREATE).at(-1)?.body as Record<string, unknown>;

describe('New campaign dialog: templates', () => {
  it('shows a card per template with channels, the metric and the starter task count', async () => {
    serve();
    open();
    const group = await screen.findByRole('group', { name: 'Type template' });
    const launch = within(group).getByRole('button', { name: /Launch/ });
    expect(launch).toHaveTextContent('Blog, Email');
    expect(launch).toHaveTextContent('Signups · 3 starter tasks');
    expect(within(group).getByRole('button', { name: /Other/ })).toHaveTextContent(
      'Your own channels',
    );
    // The default is Launch, as in the mockup.
    expect(launch).toHaveAttribute('aria-pressed', 'true');
  });

  it('fills channels and the create body from the picked template', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await user.click(await screen.findByRole('button', { name: /Webinar/ }));
    expect(screen.getByRole('button', { name: 'Remove Zoom' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Remove LinkedIn' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Remove Blog' })).toBeNull();
    await user.type(screen.getByLabelText('Name'), 'Fall webinar');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    expect(createBody()).toMatchObject({
      name: 'Fall webinar',
      type: 'webinar',
      template_id: 'tpl-webinar',
      channels: ['Zoom', 'LinkedIn'],
      owner: viewer.id,
      seed_tasks: true,
    });
  });
});

describe('New campaign dialog: fields', () => {
  it('requires a name and sends nothing without one', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    expect(screen.getByRole('alert')).toHaveTextContent('Add a name to create the campaign.');
    expect(requestsTo('POST', CREATE)).toHaveLength(0);
  });

  it('adds and removes channels, so the Other type can bring its own (R1)', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await user.click(await screen.findByRole('button', { name: /Other/ }));
    const box = screen.getByLabelText('Channels');
    await user.type(box, 'Podcast{Enter}');
    await user.type(box, 'Newsletter,');
    expect(screen.getByRole('button', { name: 'Remove Podcast' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Remove Newsletter' })).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Remove Podcast' }));
    await user.type(screen.getByLabelText('Name'), 'Own channels');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    expect(createBody()).toMatchObject({ type: 'other', channels: ['Newsletter'] });
  });

  it('sends budget in minor units, audience, slug, dates and the goal', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    await user.type(screen.getByLabelText('Slug (utm_campaign)'), 'spring-launch');
    await user.type(screen.getByLabelText('Budget'), '2500.5');
    expect(await screen.findByText('USD')).toBeInTheDocument();
    await user.type(screen.getByLabelText('Audience'), 'QA leads');
    await user.type(screen.getByLabelText('Target'), '50');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    const body = createBody();
    expect(body).toMatchObject({
      slug: 'spring-launch',
      audience: 'QA leads',
      budget_planned: { amount_minor: 250050, currency: 'USD' },
      goal: { metric_key: 'MET-3', target: 50 },
    });
    expect(body['start']).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect((body['goal'] as { due_date: string }).due_date).toBe(body['end']);
  });

  it('sends the budget in the euro company currency, with a fixed unit and no select', async () => {
    serve(undefined, () => ({ body: { currency: 'EUR', other_currency_rows: null } }));
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    expect(await screen.findByText('EUR')).toBeInTheDocument();
    expect(screen.queryByLabelText('Currency')).toBeNull();
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    await user.type(screen.getByLabelText('Budget'), '900');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    expect(createBody()).toMatchObject({
      budget_planned: { amount_minor: 90000, currency: 'EUR' },
    });
  });

  it('holds a typed budget back while the currency is unknown, and recovers on retry', async () => {
    let failing = true;
    serve(undefined, () =>
      failing
        ? { status: 500, body: { type: 'x', title: 'Server error', status: 500 } }
        : { body: { currency: 'EUR', other_currency_rows: null } },
    );
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    // No budget typed: the currency is not needed, so the draft can still be created.
    expect(screen.getByRole('button', { name: 'Create draft' })).toBeEnabled();
    await user.type(screen.getByLabelText('Budget'), '900');
    expect(await screen.findByText(/company currency is not known yet/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Create draft' })).toBeDisabled();
    failing = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('EUR')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Create draft' })).toBeEnabled();
    });
    expect(requestsTo('POST', CREATE)).toHaveLength(0);
  });

  it('leaves the goal empty with a hint when the template metric cannot be measured', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await user.click(await screen.findByRole('button', { name: /Webinar/ }));
    expect(screen.getByLabelText('Goal metric')).toHaveValue('');
    expect(
      screen.getByText(
        "Not measured: this template's metric can't be measured yet; pick a goal after creating.",
      ),
    ).toBeInTheDocument();
    await user.type(screen.getByLabelText('Name'), 'No goal webinar');
    await user.type(screen.getByLabelText('Target'), '50');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    const body = createBody();
    expect(body).toMatchObject({ type: 'webinar', template_id: 'tpl-webinar' });
    expect(body).not.toHaveProperty('goal');
  });

  it('still applies a measurable template goal', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await user.click(await screen.findByRole('button', { name: /Launch/ }));
    expect(screen.getByLabelText('Goal metric')).toHaveValue('MET-3');
    expect(screen.queryByText(/can't be measured yet/)).not.toBeInTheDocument();
  });

  it('sends no goal without a target, and no slug when empty', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Plain');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    expect(createBody()).not.toHaveProperty('goal');
    expect(createBody()).not.toHaveProperty('slug');
  });

  it('seeds tasks by default and can turn it off', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    const box = screen.getByRole('checkbox', { name: 'Create the starter tasks' });
    expect(box).toBeChecked();
    await user.click(box);
    await user.type(screen.getByLabelText('Name'), 'No tasks');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    expect(createBody()).toMatchObject({ seed_tasks: false });
  });

  it('shows the slug helper text and no placeholder for agent tools', async () => {
    serve();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    expect(
      screen.getByText('Set at creation and immutable once a tracked link exists.'),
    ).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Draft the plan with an agent' })).toBeNull();
    expect(screen.queryByText(/CM5|Arrives with/)).toBeNull();
  });

  it('lists owners by name and defaults to the signed-in person', async () => {
    serve();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    const owner = screen.getByLabelText('Owner');
    expect(owner).toHaveValue(viewer.id);
    expect(within(owner).getByRole('option', { name: 'Marcus Chen' })).toBeInTheDocument();
  });
});

describe('New campaign dialog: not_trackable_reason (R1)', () => {
  it('sets the reason on the new draft with a patch', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Brand push');
    await user.type(screen.getByLabelText('No tracked link applies'), 'brand, not trackable');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', '/api/v1/campaigns/MC-9')).toHaveLength(1);
    });
    expect(requestsTo('PATCH', '/api/v1/campaigns/MC-9')[0]?.body).toEqual({
      not_trackable_reason: 'brand, not trackable',
    });
    expect(createBody()).not.toHaveProperty('not_trackable_reason');
  });

  it('does not patch without a reason', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Tracked');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(navigate).toHaveBeenCalled();
    });
    expect(requestsTo('PATCH', '/api/v1/campaigns/MC-9')).toHaveLength(0);
  });
});

describe('New campaign dialog: width (mockup 780px)', () => {
  it('overrides the dialog width instead of a max-width that cannot widen it', async () => {
    serve();
    open();
    const dialog = await screen.findByRole('dialog', { name: 'New campaign' });
    expect(dialog.className).toContain('@min-[600px]:w-[min(780px,calc(100%-32px))]');
    expect(dialog.className).not.toContain('max-w-[780px]');
  });
});

describe('New campaign dialog: end date and the reason follow-up', () => {
  it('sends null for an empty end date (an always-on campaign), never an empty string', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Always on');
    await user.clear(screen.getByLabelText('End'));
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(requestsTo('POST', CREATE)).toHaveLength(1);
    });
    expect(createBody()['end']).toBeNull();
    expect(createBody()).not.toHaveProperty('goal');
  });

  it('asks for a goal date when a goal is typed and there is no end date', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Always on');
    await user.clear(screen.getByLabelText('End'));
    await user.type(screen.getByLabelText('Target'), '50');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Add a goal date');
    expect(requestsTo('POST', CREATE)).toHaveLength(0);
  });

  it('keeps the created draft when saving the reason fails, and never creates a second one', async () => {
    respondWith((request) => {
      if (request.method === 'GET' && request.path.endsWith('/templates'))
        return { body: TEMPLATES };
      if (request.method === 'POST' && request.path === CREATE)
        return { status: 201, body: created };
      if (request.method === 'PATCH')
        return {
          status: 403,
          body: { code: 'forbidden', title: 'Forbidden', status: 403 },
        };
      return { body: {} };
    });
    const user = userEvent.setup();
    const { onOpenChange } = open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Brand push');
    await user.type(screen.getByLabelText('No tracked link applies'), 'brand, not trackable');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(navigate).toHaveBeenCalledWith({ to: '/campaigns/$key', params: { key: 'MC-9' } });
    });
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(notify).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining('Created MC-9') as unknown }),
    );
    expect(requestsTo('POST', CREATE)).toHaveLength(1);
    expect(screen.queryByRole('alert')).toBeNull();
  });
});

describe('New campaign dialog: results', () => {
  it('opens the new campaign page and closes the dialog on success', async () => {
    serve();
    const user = userEvent.setup();
    const { onOpenChange } = open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    await waitFor(() => {
      expect(navigate).toHaveBeenCalledWith({ to: '/campaigns/$key', params: { key: 'MC-9' } });
    });
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('shows slug_taken next to the slug field and keeps the dialog open', async () => {
    serve(() => ({
      status: 409,
      body: {
        code: 'conflict',
        module_code: 'campaigns.slug_taken',
        title: 'Slug taken',
        status: 409,
      },
    }));
    const user = userEvent.setup();
    const { onOpenChange } = open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    await user.type(screen.getByLabelText('Slug (utm_campaign)'), 'taken-slug');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('That slug is already used by another campaign.');
    expect(screen.getByLabelText('Slug (utm_campaign)')).toHaveAttribute('aria-invalid', 'true');
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });

  it('rejects a malformed slug before sending', async () => {
    serve();
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    await user.type(screen.getByLabelText('Slug (utm_campaign)'), 'Bad Slug!');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Use lower case letters, digits and dashes only.',
    );
    expect(requestsTo('POST', CREATE)).toHaveLength(0);
  });

  it('shows a Needs review notice for a 202 and does not navigate', async () => {
    serve(() => ({
      status: 202,
      body: { status: 'proposed', proposal: 'PC-31', review_url: '/inbox/review/PC-31' },
    }));
    const user = userEvent.setup();
    const { onOpenChange } = open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Agent idea');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    expect(await screen.findByText(/Needs review/)).toBeInTheDocument();
    expect(screen.getByText(/PC-31/)).toBeInTheDocument();
    expect(navigate).not.toHaveBeenCalled();
    expect(screen.queryByRole('button', { name: 'Create draft' })).toBeNull();
    await user.click(screen.getByText('Close', { selector: 'button' }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('shows the server message for another failure', async () => {
    serve(() => ({
      status: 422,
      body: {
        code: 'validation_failed',
        module_code: 'campaigns.unknown_person',
        title: 'Unknown person',
        status: 422,
      },
    }));
    const user = userEvent.setup();
    open();
    await screen.findByRole('group', { name: 'Type template' });
    await user.type(screen.getByLabelText('Name'), 'Spring launch');
    await user.click(screen.getByRole('button', { name: 'Create draft' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('That person was not found.');
  });
});

describe('New campaign dialog accessibility', () => {
  it('has no serious axe violations', async () => {
    serve();
    open();
    await screen.findByRole('dialog', { name: 'New campaign' });
    expect(await runAxe(document.body)).toEqual([]);
  });
});
