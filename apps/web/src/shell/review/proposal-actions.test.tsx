import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { onlineManager } from '@tanstack/react-query';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer } from '@/data/current';
import * as notifications from '@/data/notify';
import { mockReview, moveTarget, settleOps } from '@/mocks/review';
import { mockTasks } from '@/mocks/tasks';
import { emitNotify, subIdsFor, wsHandlers } from '@/mocks/realtime';
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { registryFromLayer } from '@/data/realtime';
import { inboxServer, openInbox } from '@/test/inbox-app';
import { deferred } from '@/test/data-layer';
import { invalidateReview } from './api';
import { detailNode, posts, proposal, renderDetail, setupReviewTests } from './detail-test-support';

setupReviewTests();
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-24T09:00:00Z'));
});
afterEach(() => {
  onlineManager.setOnline(true);
  vi.useRealTimers();
  vi.restoreAllMocks();
});
const button = (name: string) => screen.getByRole('button', { name });
const dialog = () => within(screen.getByRole('dialog'));
const changedTitle = 'Reviewer launch title';
async function editTitle() {
  await userEvent.click(await screen.findByRole('button', { name: 'Edit & approve' }));
  fireEvent.change(dialog().getByRole('textbox', { name: 'Title' }), {
    target: { value: changedTitle },
  });
}

describe('Proposal actions @SHL-FR-62 @SHL-FR-66', () => {
  it.each([
    ['PC-1', 0, ['Approve', 'Edit & approve', 'Reject']],
    ['PC-1', 1, ['Approve', 'Edit & approve', 'Reject']],
    ['PC-1', 2, []],
    ['PC-3', 1, []],
    ['PC-11', 0, ['Approve', 'Edit & approve', 'Reject']],
    ['PC-4', 0, ['Retry']],
    ['PC-5', 0, ['Revert']],
    ['PC-9', 1, ['Revert']],
    ['PC-7', 0, []],
    ['PC-6', 0, []],
    ['PC-10', 0, []],
    ['PC-8', 0, ['Approve', 'Reject']],
  ] as const)('offers eligible decisions for %s and viewer %s', async (key, viewer, offered) => {
    await renderDetail(key, viewer);
    await screen.findByText(proposal(key).kind);
    const actions = screen.queryByRole('group', { name: 'Proposal actions' });
    expect(
      actions
        ? within(actions)
            .queryAllByRole('button')
            .map((b) => b.textContent)
        : [],
    ).toEqual(offered);
  });

  it.each(['approved', 'expired', 'withdrawn', 'reverted'] as const)(
    'offers no decision for %s',
    async (state) => {
      proposal().state = state;
      await renderDetail();
      await screen.findByText('tasks.edit');
      expect(screen.queryByRole('group', { name: 'Proposal actions' })).toBeNull();
    },
  );

  it('approves with the displayed version and key, invalidates reads and reports Applied', async () => {
    const toast = vi.spyOn(notifications, 'notify');
    await renderDetail();
    await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
    await screen.findByText('Applied', { exact: true });
    expect(posts()[0]).toMatchObject({
      path: '/api/v1/review/proposals/PC-1:approve',
      ifMatch: '"1"',
      body: {},
    });
    expect(posts()[0]?.idempotencyKey).toBeTruthy();
    expect(toast).toHaveBeenCalledWith({ title: 'Applied' });
    expect(mockTasks.items.get('T-1')?.title).toBe('Acme launch task');
  });

  it('offers decisions through a UUID deep link and approves using that identifier', async () => {
    const { id, version } = proposal();
    const app = await openInbox(`/inbox/review?item=${id}`);
    await screen.findByText('tasks.edit');
    const actions = screen.getByRole('group', { name: 'Proposal actions' });
    expect(
      within(actions)
        .getAllByRole('button')
        .map((button) => button.textContent),
    ).toEqual(['Approve', 'Edit & approve', 'Reject']);
    await userEvent.click(within(actions).getByRole('button', { name: 'Approve' }));
    await within(screen.getByRole('region', { name: 'Proposal detail' })).findByText('Applied', {
      exact: true,
    });
    expect(posts()[0]).toMatchObject({
      path: `/api/v1/review/proposals/${id}:approve`,
      ifMatch: `"${String(version)}"`,
      body: {},
    });
    expect(posts()[0]?.idempotencyKey).toBeTruthy();
    expect(app.router.state.location.search.item).toBe(id);
    expect(mockTasks.items.get('T-1')?.title).toBe('Acme launch task');
  });

  it.each([
    ['PC-1', 'Approve', 'Applying…'],
    ['PC-4', 'Retry', 'Retrying…'],
    ['PC-5', 'Revert', 'Reverting…'],
  ])('shows held %s work until silent polling settlement', async (key, action, status) => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    mockReview.holdOps = true;
    await renderDetail(key);
    await userEvent.click(await screen.findByRole('button', { name: action }));
    if (action === 'Revert')
      await userEvent.click(dialog().getByRole('button', { name: 'Revert' }));
    await screen.findByText(status, { exact: true });
    expect(screen.queryByRole('group', { name: 'Proposal actions' })).toBeNull();
    settleOps({ notify: false });
    await act(() => vi.advanceTimersByTimeAsync(3001));
    await waitFor(() => {
      expect(screen.queryByText(status, { exact: true })).toBeNull();
    });
  });

  it('sends only edited fields and a note', async () => {
    await renderDetail();
    await editTitle();
    fireEvent.change(dialog().getByRole('textbox', { name: 'Note (optional)' }), {
      target: { value: 'Checked the source' },
    });
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({
      edits: { title: changedTitle },
      note: 'Checked the source',
    });
    await screen.findByText('Applied', { exact: true });
    expect(mockTasks.items.get('T-1')?.title).toBe(changedTitle);
  });

  it('uses plain approve without edits when the draft is unchanged', async () => {
    await renderDetail();
    await userEvent.click(await screen.findByRole('button', { name: 'Edit & approve' }));
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    await waitFor(() => {
      expect(posts()[0]?.body).toEqual({});
    });
  });

  it('keeps server validation inline in an edited approval and in rejection @SHL-FR-62', async () => {
    inboxServer.use(
      http.post('/api/v1/review/proposals/:key\\:approve', () =>
        HttpResponse.json(
          { status: 422, code: 'validation_failed', detail: 'Use a shorter title' },
          { status: 422 },
        ),
      ),
      http.post('/api/v1/review/proposals/:key\\:reject', () =>
        HttpResponse.json(
          { status: 422, code: 'validation_failed', detail: 'Explain this rejection' },
          { status: 422 },
        ),
      ),
    );
    await renderDetail();
    await editTitle();
    const note = dialog().getByRole('textbox', { name: 'Note (optional)' });
    expect(note).toHaveAttribute('maxlength', '2000');
    fireEvent.change(note, { target: { value: 'a'.repeat(2001) } });
    expect(dialog().getByRole('button', { name: 'Edit & approve' })).toBeDisabled();
    fireEvent.change(note, { target: { value: '' } });
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    expect(await screen.findByText('Use a shorter title')).toBeVisible();
    expect(dialog().getByRole('textbox', { name: 'Title' })).toHaveValue(changedTitle);
    await userEvent.click(dialog().getByRole('button', { name: 'Cancel' }));
    await userEvent.click(button('Reject'));
    await userEvent.click(dialog().getByRole('combobox', { name: 'Reason' }));
    await userEvent.click(await screen.findByRole('option', { name: 'Other' }));
    await userEvent.click(dialog().getByRole('button', { name: 'Reject' }));
    expect(await screen.findByText('Explain this rejection')).toBeVisible();
  });

  it('approves edited Markdown and exposes the original proposal @SHL-FR-61 @SHL-FR-62', async () => {
    await renderDetail('PC-2');
    await userEvent.click(await screen.findByRole('button', { name: 'Edit & approve' }));
    fireEvent.change(dialog().getByRole('textbox', { name: 'Markdown' }), {
      target: { value: '# Reviewer guide' },
    });
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    await screen.findByText('Applied', { exact: true });
    expect(posts()[0]?.body).toEqual({ edits: { description: '# Reviewer guide' } });
    expect(mockReview.longText.get('T-2')).toBe('# Reviewer guide');
    await userEvent.click(button('Show the original proposal'));
    expect(screen.getByRole('region', { name: 'Original proposal' })).toBeInTheDocument();
  });

  it('does not offer decisions on a policy intent @SHL-FR-66', async () => {
    proposal().decided_by = 'policy';
    await renderDetail();
    expect(await screen.findByText('Being applied automatically')).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Proposal actions' })).toBeNull();
  });

  it('retains local edits across a notice refetch and warns when the version moves', async () => {
    inboxServer.use(...wsHandlers);
    const app = await renderDetail();
    const rt = new RealtimeClient({
      url: `${location.origin.replace(/^http/, 'ws')}/api/v1/ws`,
      client: 'web/test',
      WebSocket,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    const attachment = attachToQueryClient(app.queryClient, rt, registryFromLayer(app.layer), {
      invalidate: (filters) => app.layer.readEpochs.invalidate(filters),
    });
    rt.connect();
    try {
      await editTitle();
      await waitFor(() => {
        expect(subIdsFor('user:me').length).toBeGreaterThan(0);
      });
      proposal().version++;
      const diff = proposal().diff;
      if (diff?.class === 'entity_patch' && diff.rows[0])
        diff.rows[0].after = 'Another proposal value';
      act(() => {
        emitNotify('user:me', { kind: 'review.proposal.submitted' });
      });
      await screen.findByText('This proposal changed since you opened it');
      expect(dialog().getByRole('textbox', { name: 'Title' })).toHaveValue(changedTitle);
      expect(dialog().getByText('This proposal changed since you opened it')).toBeVisible();
    } finally {
      attachment.detach();
      rt.stop();
    }
  });

  it('validates numeric edits and leaves unsupported rows read-only', async () => {
    const p = proposal();
    if (p.diff?.class !== 'entity_patch') throw new Error('Expected patch');
    p.diff.rows.push(
      { field: 'count', label: 'Count', value_type: 'number', before: 1, after: 2 },
      { field: 'owner', label: 'Owner', value_type: 'people', before: [], after: [p.created_by] },
    );
    await renderDetail();
    await userEvent.click(await screen.findByRole('button', { name: 'Edit & approve' }));
    expect(dialog().queryByRole('textbox', { name: 'Owner' })).toBeNull();
    fireEvent.change(dialog().getByRole('textbox', { name: 'Count' }), {
      target: { value: 'not a number' },
    });
    expect(dialog().getByText('Enter a valid number for Count')).toBeVisible();
    expect(dialog().getByRole('button', { name: 'Edit & approve' })).toBeDisabled();
    expect(posts()).toHaveLength(0);
  });

  it('serializes changed numbers, dates and enums with their effective values @SHL-FR-62', async () => {
    const p = proposal();
    if (p.diff?.class !== 'entity_patch') throw new Error('Expected patch');
    p.diff.rows.push(
      { field: 'count', label: 'Count', value_type: 'number', before: 1, after: 2 },
      { field: 'due', label: 'Due date', value_type: 'date', before: null, after: '2026-10-24' },
      { field: 'status', label: 'Status', value_type: 'enum', before: 'open', after: 'done' },
    );
    let body: unknown;
    inboxServer.use(
      http.post('/api/v1/review/proposals/PC-1\\:approve', async ({ request }) => {
        body = await request.json();
        p.state = 'applied';
        p.version++;
        return HttpResponse.json(p);
      }),
    );
    await renderDetail();
    await userEvent.click(await screen.findByRole('button', { name: 'Edit & approve' }));
    expect(dialog().getByRole('textbox', { name: 'Count' })).toHaveValue('2');
    expect(dialog().getByLabelText('Due date')).toHaveValue('2026-10-24');
    expect(dialog().getByRole('textbox', { name: 'Status' })).toHaveValue('done');
    fireEvent.change(dialog().getByRole('textbox', { name: 'Count' }), {
      target: { value: '3.5' },
    });
    fireEvent.change(dialog().getByLabelText('Due date'), { target: { value: '2026-11-01' } });
    fireEvent.change(dialog().getByRole('textbox', { name: 'Status' }), {
      target: { value: 'open' },
    });
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    await screen.findByText('Applied', { exact: true });
    expect(body).toEqual({ edits: { count: 3.5, due: '2026-11-01', status: 'open' } });
  });

  it('settles a held retry from a realtime notice before the poll @SHL-FR-62', async () => {
    inboxServer.use(...wsHandlers);
    mockReview.holdOps = true;
    const app = await renderDetail('PC-4');
    const rt = new RealtimeClient({
      url: `${location.origin.replace(/^http/, 'ws')}/api/v1/ws`,
      client: 'web/test',
      WebSocket,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    const attachment = attachToQueryClient(app.queryClient, rt, registryFromLayer(app.layer), {
      invalidate: (filters) => app.layer.readEpochs.invalidate(filters),
    });
    rt.connect();
    try {
      await waitFor(() => {
        expect(subIdsFor('user:me').length).toBeGreaterThan(0);
      });
      await userEvent.click(await screen.findByRole('button', { name: 'Retry' }));
      await screen.findByText('Retrying…');
      const start = performance.now();
      act(() => {
        settleOps();
      });
      await screen.findByText('Applied', { exact: true });
      expect(performance.now() - start).toBeLessThan(2500);
    } finally {
      attachment.detach();
      rt.stop();
    }
  });

  it('debounces the long-text preview and keeps a large rewrite responsive', async () => {
    await renderDetail('PC-2');
    await userEvent.click(await screen.findByRole('button', { name: 'Edit & approve' }));
    vi.useFakeTimers();
    const editor = dialog().getByRole('textbox', { name: 'Markdown' });
    const preview = dialog().getByRole('region', { name: 'Edit preview' });
    fireEvent.change(editor, { target: { value: 'Fresh wording' } });
    expect(preview).not.toHaveTextContent('Fresh wording');
    await act(() => vi.advanceTimersByTimeAsync(299));
    expect(preview).not.toHaveTextContent('Fresh wording');
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(
      Array.from(preview.querySelectorAll('ins'))
        .map((n) => n.textContent)
        .join(' '),
    ).toContain('wording');
    const started = performance.now();
    fireEvent.change(editor, { target: { value: 'x'.repeat(61000) } });
    expect(editor).toHaveValue('x'.repeat(61000));
    expect(performance.now() - started).toBeLessThan(300);
    await act(() => vi.advanceTimersByTimeAsync(300));
    expect(preview).toHaveTextContent('Too many changes to compare word by word');
    expect(dialog().getByRole('button', { name: 'Edit & approve' })).toBeEnabled();
  });

  it('requires a rejection reason and sends its note', async () => {
    await renderDetail();
    await userEvent.click(await screen.findByRole('button', { name: 'Reject' }));
    expect(dialog().getByRole('button', { name: 'Reject' })).toBeDisabled();
    await userEvent.click(dialog().getByRole('combobox', { name: 'Reason' }));
    await userEvent.click(await screen.findByRole('option', { name: 'Low quality' }));
    fireEvent.change(dialog().getByRole('textbox', { name: 'Note (optional)' }), {
      target: { value: 'Please check the figures' },
    });
    expect(dialog().getByText('24 / 2,000')).toBeVisible();
    await userEvent.click(dialog().getByRole('button', { name: 'Reject' }));
    await screen.findByText('Rejected', { exact: true });
    expect(posts()[0]?.body).toEqual({
      reason_code: 'low_quality',
      note: 'Please check the figures',
    });
  });

  it.each([
    ['PC-4', 'Retry', 'Applied'],
    ['PC-5', 'Revert', 'Reverted'],
    ['PC-9', 'Revert', 'Reverted'],
  ])('performs %s %s @SHL-FR-64', async (key, action, state) => {
    await renderDetail(key);
    await userEvent.click(await screen.findByRole('button', { name: action }));
    if (action === 'Revert')
      await userEvent.click(dialog().getByRole('button', { name: 'Revert' }));
    expect(await screen.findByText(state, { exact: true })).toBeVisible();
  });

  it('shows revert conflict with the current values @SHL-FR-64', async () => {
    moveTarget('T-3');
    await renderDetail('PC-9');
    await userEvent.click(await screen.findByRole('button', { name: 'Revert' }));
    await userEvent.click(dialog().getByRole('button', { name: 'Revert' }));
    expect(
      await screen.findByText("Can't revert: the target changed after this was applied"),
    ).toBeVisible();
    expect(screen.getByRole('region', { name: 'Current target values' })).toHaveTextContent(
      'status',
    );
  });

  it('keeps a created entity revert conflict and its current values across refetch @SHL-FR-64', async () => {
    const app = await renderDetail('PC-3');
    await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
    await screen.findByText('Applied', { exact: true });
    await waitFor(() => {
      expect(app.queryClient.isFetching()).toBe(0);
    });
    const ref = proposal('PC-3').applied?.created_ref;
    if (!ref) throw new Error('Missing created task');
    moveTarget(ref);
    const gate = deferred<undefined>();
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-3', async () => {
        await gate.promise;
        return HttpResponse.json(proposal('PC-3'));
      }),
    );
    try {
      await userEvent.click(button('Revert'));
      await userEvent.click(dialog().getByRole('button', { name: 'Revert' }));
      const current = await screen.findByRole('region', { name: 'Current target values' });
      expect(current).toHaveTextContent("Can't revert: the target changed after this was applied");
      expect(current).toHaveTextContent('Launch checklist');
      expect(current).toHaveTextContent('todo');
      gate.resolve(undefined);
      await act(() => invalidateReview(app.layer));
      expect(screen.getByRole('region', { name: 'Current target values' })).toHaveTextContent(
        'Launch checklist',
      );
      expect(proposal('PC-3').state).toBe('applied');
      expect(mockTasks.items.has(ref)).toBe(true);
      app.layer.generation.advance();
      app.rerenderContent(detailNode('PC-3'));
      await waitFor(() => {
        expect(screen.queryByRole('region', { name: 'Current target values' })).toBeNull();
      });
    } finally {
      gate.resolve(undefined);
    }
  });

  it.each(['version', 'state', 'redacted', 'query error', 'key changed'])(
    'discards a created entity revert conflict after %s changes @SHL-FR-64 @SHL-FR-66',
    async (cause) => {
      const app = await renderDetail('PC-3');
      await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
      await screen.findByText('Applied', { exact: true });
      const ref = proposal('PC-3').applied?.created_ref;
      if (!ref) throw new Error('Missing created task');
      moveTarget(ref);
      await userEvent.click(button('Revert'));
      await userEvent.click(dialog().getByRole('button', { name: 'Revert' }));
      await screen.findByRole('region', { name: 'Current target values' });
      await act(() => invalidateReview(app.layer));
      const p = proposal('PC-3');
      if (cause === 'key changed') app.rerenderContent(detailNode('PC-1'));
      else {
        if (cause === 'version') p.version++;
        if (cause === 'state') p.state = 'reverted';
        if (cause === 'redacted') p.redacted = true;
        if (cause === 'query error')
          inboxServer.use(
            http.get(
              '/api/v1/review/proposals/PC-3',
              () => new HttpResponse(null, { status: 403 }),
            ),
          );
        await act(() => invalidateReview(app.layer));
      }
      await waitFor(() => {
        expect(screen.queryByRole('region', { name: 'Current target values' })).toBeNull();
      });
    },
  );

  it('rebases an edited approval with its note, recovery ETag and a fresh key @SHL-FR-63', async () => {
    const app = await renderDetail();
    await editTitle();
    fireEvent.change(dialog().getByRole('textbox', { name: 'Note (optional)' }), {
      target: { value: 'Verified' },
    });
    moveTarget('T-1');
    const gate = deferred<undefined>();
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-1', async () => {
        await gate.promise;
        return HttpResponse.json(proposal());
      }),
    );
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    const recovery = await screen.findByRole('region', { name: 'Review again' });
    expect(recovery).toHaveTextContent(changedTitle);
    expect(within(recovery).getByRole('columnheader', { name: 'Current' })).toBeVisible();
    expect(within(recovery).getByRole('columnheader', { name: 'Proposed' })).toBeVisible();
    expect(dialog().getByRole('textbox', { name: 'Title' })).toHaveValue(changedTitle);
    const recoveryVersion = proposal().version;
    const targetVersion = mockTasks.items.get('T-1')?.version;
    gate.resolve(undefined);
    await act(() => invalidateReview(app.layer));
    expect(screen.getByRole('region', { name: 'Review again' })).toHaveTextContent(changedTitle);
    expect(screen.queryByText('This proposal changed since you opened it')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Approve against current' }));
    await screen.findByText('Applied', { exact: true });
    expect(posts()[1]).toMatchObject({
      path: '/api/v1/review/proposals/PC-1:approve',
      ifMatch: `"${String(recoveryVersion)}"`,
      body: { edits: { title: changedTitle }, note: 'Verified', target_version: targetVersion },
    });
    expect(posts()[1]?.idempotencyKey).not.toBe(posts()[0]?.idempotencyKey);
    expect(mockTasks.items.get('T-1')?.title).toBe(changedTitle);
  });

  it('rebases a stale retry with :retry and never :approve @SHL-FR-63', async () => {
    moveTarget('T-2');
    await renderDetail('PC-4');
    await userEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Retry against current' }));
    await screen.findByText('Applied', { exact: true });
    expect(posts().map((r) => r.path)).toEqual([
      '/api/v1/review/proposals/PC-4:retry',
      '/api/v1/review/proposals/PC-4:retry',
    ]);
    expect(posts()[1]?.idempotencyKey).not.toBe(posts()[0]?.idempotencyKey);
  });

  it('disables recovery without a positive current version and renders unknown shapes as text @SHL-FR-63', async () => {
    inboxServer.use(
      http.post('/api/v1/review/proposals/PC-1\\:approve', () =>
        HttpResponse.json(
          {
            code: 'proposal_stale',
            status: 409,
            title: 'Stale',
            current: { nested: { title: '<img>' } },
          },
          { status: 409, headers: { ETag: '"2"' } },
        ),
      ),
    );
    await renderDetail();
    await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
    expect(
      await screen.findByText('The current version is unknown; reload and review again'),
    ).toBeVisible();
    expect(button('Approve against current')).toBeDisabled();
    expect(screen.getByRole('region', { name: 'Review again' })).toHaveTextContent(
      '{"title":"<img>"}',
    );
  });

  it('disables recovery without the 409 ETag even if the target version is known @SHL-FR-63', async () => {
    inboxServer.use(
      http.post('/api/v1/review/proposals/PC-4\\:retry', () =>
        HttpResponse.json(
          {
            code: 'proposal_stale',
            status: 409,
            current: { version: 3, fields: { title: 'Current title' } },
          },
          { status: 409 },
        ),
      ),
    );
    await renderDetail('PC-4');
    await userEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('button', { name: 'Retry against current' })).toBeDisabled();
    expect(
      screen.getByText('The current version is unknown; reload and review again'),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Reject' })).toBeNull();
  });

  it('clears recovery when the proposal passes its recovery version @SHL-FR-63', async () => {
    const app = await renderDetail();
    moveTarget('T-1');
    await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
    await screen.findByRole('button', { name: 'Approve against current' });
    proposal().version++;
    await act(() => invalidateReview(app.layer));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Approve against current' })).toBeNull();
    });
  });

  it.each(['generation', 'redacted', 'row removed', 'query error', 'decided', 'key changed'])(
    'discards an edit draft after %s @SHL-FR-66',
    async (cause) => {
      const app = await renderDetail();
      await editTitle();
      if (cause === 'generation') {
        getDataLayer().generation.advance();
      } else if (cause === 'key changed') app.rerenderContent(detailNode('PC-2'));
      else {
        if (cause === 'redacted') proposal().redacted = true;
        const diff = proposal().diff;
        if (cause === 'row removed' && diff?.class === 'entity_patch') diff.rows = [];
        if (cause === 'decided') proposal().state = 'rejected';
        if (cause === 'query error')
          inboxServer.use(
            http.get(
              '/api/v1/review/proposals/PC-1',
              () => new HttpResponse(null, { status: 403 }),
            ),
          );
        await act(() => invalidateReview(app.layer));
      }
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
      });
      expect(await screen.findByText(/Draft discarded/)).toBeVisible();
    },
  );

  it.each(['redacted', 'row removed', 'generation'])(
    'discards a stale snapshot after %s @SHL-FR-66',
    async (cause) => {
      const app = await renderDetail();
      moveTarget('T-1');
      await userEvent.click(await screen.findByRole('button', { name: 'Approve' }));
      await screen.findByRole('button', { name: 'Approve against current' });
      if (cause === 'generation') {
        app.layer.generation.advance();
        app.rerenderContent(detailNode());
      } else {
        if (cause === 'redacted') proposal().redacted = true;
        else {
          const diff = proposal().diff;
          if (diff?.class === 'entity_patch') diff.rows = [];
        }
        await act(() => invalidateReview(app.layer));
      }
      await waitFor(() => {
        expect(screen.queryByRole('button', { name: 'Approve against current' })).toBeNull();
      });
    },
  );

  it('disables controls while in flight and offline', async () => {
    await renderDetail();
    await screen.findByRole('button', { name: 'Approve' });
    act(() => {
      onlineManager.setOnline(false);
    });
    expect(button('Approve')).toBeDisabled();
    act(() => {
      onlineManager.setOnline(true);
    });
    mockReview.delayMs = 100;
    await userEvent.click(button('Approve'));
    expect(button('Approve')).toBeDisabled();
    expect(button('Reject')).toBeDisabled();
    await screen.findByText('Applied', { exact: true });
    expect(posts()).toHaveLength(1);
  });

  it('handles a/e/r only outside text fields and confirms outbound approval @SHL-FR-65', async () => {
    const app = await renderDetail();
    await screen.findByRole('button', { name: 'Approve' });
    fireEvent.keyDown(document.body, { key: 'e', code: 'KeyE' });
    const editor = await screen.findByRole('textbox', { name: 'Title' });
    fireEvent.keyDown(editor, { key: 'a', code: 'KeyA' });
    expect(posts()).toHaveLength(0);
    await userEvent.click(dialog().getByRole('button', { name: 'Cancel' }));
    fireEvent.keyDown(document.body, { key: 'r', code: 'KeyR' });
    await screen.findByRole('dialog', { name: 'Reject proposal' });
    await userEvent.click(dialog().getByRole('button', { name: 'Cancel' }));
    fireEvent.keyDown(document.body, { key: 'a', code: 'KeyA' });
    await screen.findByText('Applied', { exact: true });
    app.rerenderContent(detailNode('PC-8'));
    await screen.findByRole('region', { name: 'Outbound preview' });
    fireEvent.keyDown(document.body, { key: 'a', code: 'KeyA' });
    const confirm = await screen.findByRole('dialog', { name: 'Approve outbound action?' });
    expect(confirm).toHaveTextContent('Acme company page');
    expect(confirm).toHaveTextContent('Meet the Acme launch.');
    expect(posts()).toHaveLength(1);
    await userEvent.click(within(confirm).getByRole('button', { name: 'Approve' }));
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
  });

  it('can reject against the recovery ETag before the detail refetch finishes @SHL-FR-63', async () => {
    await renderDetail();
    await screen.findByRole('button', { name: 'Approve' });
    moveTarget('T-1');
    const gate = deferred<undefined>();
    inboxServer.use(
      http.get('/api/v1/review/proposals/PC-1', async () => {
        await gate.promise;
        return HttpResponse.json(proposal());
      }),
    );
    try {
      await userEvent.click(button('Approve'));
      await screen.findByRole('button', { name: 'Approve against current' });
      const version = proposal().version;
      await userEvent.click(button('Reject'));
      await userEvent.click(dialog().getByRole('combobox', { name: 'Reason' }));
      await userEvent.click(await screen.findByRole('option', { name: 'Wrong' }));
      await userEvent.click(dialog().getByRole('button', { name: 'Reject' }));
      await waitFor(() => {
        expect(posts()).toHaveLength(2);
      });
      expect(posts()[1]?.ifMatch).toBe(`"${String(version)}"`);
      await waitFor(() => {
        expect(proposal().state).toBe('rejected');
      });
    } finally {
      gate.resolve(undefined);
    }
  });

  it('clears an edited stale snapshot with an unknown current shape when its field disappears @SHL-FR-63 @SHL-FR-66', async () => {
    inboxServer.use(
      http.post('/api/v1/review/proposals/PC-1\\:approve', () =>
        HttpResponse.json(
          { code: 'proposal_stale', status: 409, current: { nested: 'Current data' } },
          { status: 409, headers: { ETag: '"1"' } },
        ),
      ),
    );
    const app = await renderDetail();
    await editTitle();
    await userEvent.click(dialog().getByRole('button', { name: 'Edit & approve' }));
    await screen.findByRole('region', { name: 'Review again' });
    const diff = proposal().diff;
    if (diff?.class !== 'entity_patch') throw new Error('Expected patch');
    diff.rows = [];
    await act(() => invalidateReview(app.layer));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Review again' })).toBeNull();
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  });
});
