import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockReview, settleOps } from '@/mocks/review';
import { MOCK_USERS } from '@/mocks/fixtures';
import { runAxe } from '@/test/axe';
import { inboxServer } from '@/test/inbox-app';
import { invalidateReview } from './api';
import { detailNode, proposal, renderDetail, setupReviewTests } from './detail-test-support';

setupReviewTests();
afterEach(() => vi.useRealTimers());
const detail = () => within(screen.getByRole('region', { name: 'Proposal detail' }));

describe('Proposal detail @SHL-FR-61', () => {
  it.each(['entity_patch', 'entity_create'] as const)(
    'resolves uncached people in the %s preview with inactive status @SHL-FR-31',
    async (kind) => {
      const person = MOCK_USERS.find((person) => person.status !== 'active')?.user;
      if (!person) throw new Error('Missing inactive person fixture');
      proposal().diff =
        kind === 'entity_patch'
          ? {
              class: 'entity_patch',
              rows: [
                {
                  field: 'owner',
                  label: 'Owner',
                  value_type: 'people',
                  before: [],
                  after: [person.id],
                },
              ],
            }
          : {
              class: 'entity_create',
              entity_kind: 'task',
              fields: [{ label: 'Owner', value_type: 'people', value: [person.id] }],
            };
      await renderDetail();
      const preview =
        kind === 'entity_patch'
          ? await screen.findByRole('table', { name: 'Proposed field changes' })
          : await screen.findByRole('list', { name: 'New entity fields' });
      expect(await within(preview).findByText(person.display_name, { exact: false })).toBeVisible();
      expect(within(preview).getByText('(inactive)')).toBeVisible();
    },
  );

  it('names the plugin that proposed it beside the person', async () => {
    const maya = MOCK_USERS[0]?.user;
    if (!maya) throw new Error('Missing person fixture');
    proposal().proposer = { type: 'integration', user_id: maya.id, integration: 'plugin:tasks' };
    const first = await renderDetail();
    expect((await detail().findByText('Maya Lind')).parentElement).toHaveTextContent(
      /^Tasks plugin for Maya Lind$/,
    );
    first.unmount();

    // For nobody, by a plugin that this page knows nothing about.
    proposal().proposer = {
      type: 'integration',
      user_id: '00000000-0000-7000-8000-000000000001',
      integration: 'plugin:coffee-rota',
    };
    await renderDetail();
    expect(await detail().findByText('Coffee rota plugin')).toBeVisible();
  });

  it('shows the field table, attribution, rationale, safe sources, confidence and guards before decisions', async () => {
    const { container } = await renderDetail();
    const table = await screen.findByRole('table', { name: 'Proposed field changes' });
    expect(table).toHaveTextContent('Acme launch task');
    expect(detail().getByRole('img', { name: 'Claude Code' })).toBeInTheDocument();
    expect(detail().getByText('AI-generated')).toBeVisible();
    expect(detail().getByText('Maya Lind').parentElement).toHaveTextContent('for Maya Lind');
    expect(detail().getByText(/You/)).toBeInTheDocument();
    expect(await detail().findByText(/Tom Becker/)).toBeInTheDocument();
    const sources = detail().getByRole('region', { name: 'Sources' });
    expect(within(sources).getByRole('link', { name: 'Acme company profile' })).toHaveAttribute(
      'rel',
      'noopener noreferrer nofollow',
    );
    expect(sources).toHaveTextContent('www.acme.example');
    expect(detail().getByRole('region', { name: 'Guard results' })).toHaveTextContent(
      'only_empty_fields: Failed',
    );
    expect(detail().getByRole('region', { name: 'Guard results' })).toHaveTextContent(
      'min_sources: Passed',
    );
    expect(detail().getByText('Confidence: 82%')).toBeInTheDocument();
    expect(
      detail()
        .getByRole('heading', { name: 'Clarify the task title' })
        .compareDocumentPosition(detail().getByRole('button', { name: 'Approve' })) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(await runAxe(container)).toEqual([]);
  });

  it.each([
    ['PC-2', 'region', 'Text changes'],
    ['PC-3', 'list', 'New entity fields'],
    ['PC-8', 'region', 'Outbound preview'],
  ])('renders %s with its class preview', async (key, role, name) => {
    await renderDetail(key);
    const preview = await screen.findByRole(role, { name });
    if (key === 'PC-3') {
      expect(preview).toHaveTextContent('Launch checklist');
      expect(detail().getByText('New task')).toBeVisible();
    }
    if (key === 'PC-8') {
      expect(preview).toHaveTextContent('66 of 3000 characters');
      expect(preview).toHaveTextContent('Acme company page');
    }
  });

  it('renders an edited long text and can show the original proposal', async () => {
    const p = proposal('PC-2');
    if (p.diff?.class !== 'long_text') throw new Error('Expected prose');
    p.diff.proposed_md = p.diff.after_md;
    p.diff.after_md = 'Reviewer wording';
    await renderDetail('PC-2');
    await userEvent.click(
      await screen.findByRole('button', { name: 'Show the original proposal' }),
    );
    const original = screen.getByRole('region', { name: 'Original proposal' });
    await userEvent.click(within(original).getByRole('button', { name: 'Preview' }));
    expect(original).toHaveTextContent('A clearer task guide');
  });

  it.each([
    [{ type: 'user', user_id: proposal().created_by }, 'Maya Lind'],
    [
      { type: 'system', user_id: proposal().created_by, component: 'outbox_publisher' },
      'outbox_publisher',
    ],
    [{ type: 'integration', user_id: proposal().created_by, integration: 'github' }, 'github'],
  ] as const)('renders actor attribution as text', async (actor, label) => {
    proposal().proposer = actor;
    await renderDetail();
    expect(await screen.findByText(label, { exact: true })).toBeInTheDocument();
  });

  it('keeps scripts inert, images click-to-load and unsafe source URLs plain', async () => {
    proposal().rationale_md =
      '<script>alert("agent")</script>\n\n![beacon](https://image.example/beacon)';
    proposal().sources = [
      {
        label: 'Unsafe source',
        url: 'javascript:alert(1)',
        ref: 'T-1',
        quote: '<img onerror=alert(1)>',
      },
    ];
    const { container } = await renderDetail();
    expect(await screen.findByText('<script>alert("agent")</script>')).toBeInTheDocument();
    expect(container.querySelector('script, img[src*="image.example"]')).toBeNull();
    expect(detail().getByRole('button', { name: /Load/ })).toBeInTheDocument();
    expect(detail().getByText('<img onerror=alert(1)>')).toBeVisible();
    expect(detail().queryByRole('link', { name: 'Unsafe source' })).toBeNull();
  });

  it('hides unknown guard shapes and shows a missing preview', async () => {
    proposal().policy_outcome = { unexpected: 'secret' };
    proposal().diff = null;
    await renderDetail();
    expect(await screen.findByText('No preview available')).toBeVisible();
    expect(detail().queryByRole('region', { name: 'Guard results' })).toBeNull();
  });

  it('shows the automatic application and its independent-source guard @SHL-FR-64', async () => {
    await renderDetail('PC-9');
    expect(await screen.findByText('Applied automatically')).toBeVisible();
    expect(screen.getByRole('region', { name: 'Guard results' })).toHaveTextContent(
      'min_sources: Passed',
    );
    expect(screen.getByRole('region', { name: 'Guard results' })).toHaveTextContent(
      'Outcome: apply_direct',
    );
  });

  it('shows redaction without rationale, sources, confidence or actions @SHL-FR-66', async () => {
    proposal().redacted = true;
    await renderDetail();
    expect(
      await screen.findByText("Some details are hidden because they include data you can't access"),
    ).toBeVisible();
    expect(detail().queryByRole('heading', { name: 'Clarify the task title' })).toBeNull();
    expect(detail().queryByRole('region', { name: 'Sources' })).toBeNull();
    expect(detail().queryByRole('button', { name: 'Approve' })).toBeNull();
  });

  it('marks test proposals with no decisions @SHL-FR-57', async () => {
    await renderDetail('PC-6');
    expect(
      await screen.findByText(
        "Test proposal: recorded only by a test run; it can't be approved or applied",
      ),
    ).toBeVisible();
    expect(detail().getByText('Test', { exact: true })).toBeVisible();
    expect(detail().queryByRole('button', { name: /Approve|Reject/ })).toBeNull();
  });

  it('shows the stale banner @SHL-FR-63', async () => {
    proposal().stale_at = proposal().created_at;
    await renderDetail();
    expect(await screen.findByText('Stale', { exact: true })).toBeVisible();
    expect(detail().getByText(/Review again/)).toBeVisible();
  });

  it('shows decision, application, errors and collapsed history @SHL-FR-62', async () => {
    const p = proposal('PC-7');
    if (!p.decision) throw new Error('Expected decision');
    p.decision.edited = true;
    p.decision.rebased_from = 3;
    p.transitions = [
      {
        seq: 1,
        from: 'pending',
        to: 'rejected',
        actor: p.proposer,
        at: p.updated_at,
        note: 'Decision recorded',
      },
    ];
    const app = await renderDetail('PC-7');
    expect(await screen.findByText('Not needed', { exact: true })).toBeVisible();
    expect(detail().getByText('Edited by reviewer')).toBeVisible();
    expect(detail().getByText('Rebased from version 3')).toBeVisible();
    const history = detail().getByText('History').closest('details');
    expect(history).not.toHaveAttribute('open');
    await userEvent.click(detail().getByText('History'));
    expect(history).toHaveTextContent('Pending → Rejected');
    app.rerenderContent(detailNode('PC-4'));
    expect(await screen.findByText('apply_unknown')).toBeVisible();
    app.rerenderContent(detailNode('PC-5'));
    expect(await screen.findByRole('region', { name: 'Application record' })).toHaveTextContent(
      'Version',
    );
  });

  it.each([
    ['apply', 'Applying…'],
    ['retry', 'Retrying…'],
    ['revert', 'Reverting…'],
  ])('announces %s and offers no decision @SHL-FR-62', async (op, label) => {
    proposal().op = op;
    await renderDetail();
    expect(await screen.findByRole('status')).toHaveTextContent(label);
    expect(detail().queryByRole('button', { name: /Approve|Reject|Retry|Revert/ })).toBeNull();
  });

  it('polls running work every 3 s and stops after silent settlement and on unmount @SHL-FR-62', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    const app = await renderDetail('PC-10');
    await screen.findByText('Retrying…');
    const count = () => mockReview.requests.filter((r) => r.path.endsWith('/PC-10')).length;
    const initial = count();
    await act(() => vi.advanceTimersByTimeAsync(2999));
    expect(count()).toBe(initial);
    await act(() => vi.advanceTimersByTimeAsync(1));
    await waitFor(() => {
      expect(count()).toBe(initial + 1);
    });
    settleOps({ notify: false });
    await act(() => vi.advanceTimersByTimeAsync(3000));
    await act(() => vi.advanceTimersByTimeAsync(1));
    await waitFor(() => {
      expect(detail().queryByText('Retrying…')).toBeNull();
    });
    const settled = count();
    await act(() => vi.advanceTimersByTimeAsync(9000));
    expect(count()).toBe(settled);
    app.rerenderContent(detailNode('PC-1'));
    await act(() => vi.advanceTimersByTimeAsync(10));
    app.unmount();
    const closed = mockReview.requests.length;
    await act(() => vi.advanceTimersByTimeAsync(9000));
    expect(mockReview.requests).toHaveLength(closed);
  });

  it('stops polling when the detail returns 404 @SHL-FR-66', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    await renderDetail('PC-10');
    await screen.findByText('Retrying…');
    const failedRead = vi.fn(() => new HttpResponse(null, { status: 404 }));
    inboxServer.use(http.get('/api/v1/review/proposals/PC-10', failedRead));
    await act(() => vi.advanceTimersByTimeAsync(3001));
    expect(await screen.findByText('Proposal not found')).toBeVisible();
    expect(failedRead).toHaveBeenCalledTimes(1);
    await act(() => vi.advanceTimersByTimeAsync(9000));
    expect(failedRead).toHaveBeenCalledTimes(1);
  });

  it.each([
    [404, 'Proposal not found'],
    [403, "You don't have access to this proposal"],
    [500, 'Could not load proposal'],
  ])('renders HTTP %s', async (status, title) => {
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-1', () => new HttpResponse(null, { status })),
    );
    const app = await renderDetail();
    expect(await screen.findByText(title)).toBeVisible();
    if (status === 500) {
      inboxServer.resetHandlers();
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      await screen.findByRole('table');
      await act(() => invalidateReview(app.layer));
      await waitFor(() => {
        expect(screen.queryByText(title)).toBeNull();
      });
    }
  });

  it('delays loading for 300 ms @SHL-FR-61', async () => {
    mockReview.delayMs = 650;
    await renderDetail();
    expect(screen.queryByText('Loading proposal…')).toBeNull();
    expect(await screen.findByText('Loading proposal…')).toBeVisible();
    await screen.findByRole('table', { name: 'Proposed field changes' });
  });

  it.each(['switch', 'unmount'])('stops a running poll on %s @SHL-FR-62', async (mode) => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    const app = await renderDetail('PC-10');
    await screen.findByText('Retrying…');
    const count = mockReview.requests.filter((r) => r.path.endsWith('/PC-10')).length;
    if (mode === 'switch') {
      app.rerenderContent(detailNode('PC-1'));
      await screen.findByRole('table', { name: 'Proposed field changes' });
    } else app.unmount();
    await act(() => vi.advanceTimersByTimeAsync(9000));
    expect(mockReview.requests.filter((r) => r.path.endsWith('/PC-10'))).toHaveLength(count);
  });

  it('polls an approved proposal without an op until it settles @SHL-FR-62', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    proposal().state = 'approved';
    await renderDetail();
    await screen.findByText('Applying…');
    proposal().state = 'applied';
    await act(() => vi.advanceTimersByTimeAsync(3000));
    await waitFor(() => {
      expect(screen.queryByText('Applying…')).toBeNull();
    });
    const count = mockReview.requests.length;
    await act(() => vi.advanceTimersByTimeAsync(9000));
    expect(mockReview.requests).toHaveLength(count);
  });

  it('shows the created ref, policy fallback, redacted error and outbound limits @SHL-FR-61 @SHL-FR-64', async () => {
    const p = proposal('PC-3');
    p.state = 'applied';
    p.applied = { created_ref: 'T-99', at: p.created_at, version: 1 };
    p.policy_outcome = {
      mode: 'direct_above',
      guards: [{ name: 'min_sources', passed: false }],
      outcome: 'proposed',
      min_confidence: 0.9,
      fallback: { code: 'guard_failed' },
    };
    const app = await renderDetail('PC-3');
    expect(await screen.findByRole('link', { name: 'T-99' })).toBeInTheDocument();
    expect(screen.getByText('Fallback: guard_failed')).toBeVisible();
    proposal('PC-4').redacted = true;
    app.rerenderContent(detailNode('PC-4'));
    expect(
      await screen.findByText(
        "The error message is hidden because it may include data you can't access.",
      ),
    ).toBeVisible();
    const outbound = proposal('PC-8').diff;
    if (outbound?.class !== 'outbound_action') throw new Error('Expected outbound');
    outbound.limit = 10;
    outbound.send_at = p.created_at;
    app.rerenderContent(detailNode('PC-8'));
    expect(await screen.findByText('66 of 10 characters · Over the limit')).toBeVisible();
  });
});

describe('Proposal detail, campaign plan sections (CM5 A9)', () => {
  it('shows sections fields of an entity_create preview as titled sections', async () => {
    proposal().diff = {
      class: 'entity_create',
      entity_kind: 'campaign',
      fields: [
        { label: 'Name', value_type: 'text', value: 'Podcast sponsorship' },
        {
          label: 'Channels',
          value_type: 'sections',
          value: [{ heading: 'Podcasts', body: 'Three dev-tool shows' }],
        },
      ],
    };
    await renderDetail();
    const plan = await screen.findByRole('region', { name: 'Campaign plan' });
    const channels = within(plan).getByRole('region', { name: 'Channels' });
    expect(within(channels).getByText('Three dev-tool shows')).toBeVisible();
    expect(
      within(await screen.findByRole('list', { name: 'New entity fields' })).getByText(
        'Podcast sponsorship',
      ),
    ).toBeVisible();
  });
});
