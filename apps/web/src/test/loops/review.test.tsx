import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockLoops, announceMockLoopProposal } from '@/mocks/loops';
import { emitNotify } from '@/mocks/realtime';
import { addMockLoopProposal, mockReview } from '@/mocks/review';
import { open, server, setupLoopsWorld, startLoopsRealtime } from './harness';

setupLoopsWorld();

const section = () => screen.findByRole('region', { name: 'Waiting for review' });
const group = async (key: string) =>
  within(await section()).findByRole('rowgroup', { name: `Proposal ${key}` });
const card = async (key: string) =>
  within(await section()).findByRole('article', { name: `Proposal ${key}` });
const decisions = () => mockReview.requests.filter((r) => r.method === 'POST');
const decisionOn = (key: string) => decisions().filter((r) => r.path.includes(`/${key}:`));

const row = (field: string, before: string, after: string, extra: object = {}) => ({
  field,
  label: field.charAt(0).toUpperCase() + field.slice(1),
  value_type: 'text' as const,
  before,
  after,
  confidence: 0.9,
  source: { label: `Source of ${field}`, quote: null, ref: null, url: null },
  ...extra,
});

/** A further field proposal on L-1's newest run. */
function addPatch(n: number, rows: ReturnType<typeof row>[], changes: object = {}) {
  addMockLoopProposal(n, {
    diff: { class: 'entity_patch', rows },
    confidence: rows[0]?.confidence ?? null,
    ...changes,
  });
  announceMockLoopProposal('L-1', `PC-${String(n)}`);
}

describe('Waiting for review: the field table (D8)', () => {
  it('shows L-1s three proposals in the mockups table, with the policy sentence and the queue link', async () => {
    await open('/loops/L-1');
    const panel = await section();
    expect(
      within(panel).getByRole('heading', { level: 3, name: 'Waiting for review' }),
    ).toBeVisible();
    expect(within(panel).getByTestId('review-count')).toHaveTextContent('3');
    expect(
      within(panel).getByText('Apply at 80% confidence or higher, review the rest'),
    ).toBeInTheDocument();
    const link = within(panel).getByRole('link', { name: 'Open in review queue' });
    expect(link).toHaveAttribute('href', '/inbox/review?loop=L-1');
    const table = within(panel).getByRole('table', { name: 'Proposed field changes' });
    for (const head of ['Company', 'Field', 'Now', 'Proposed', 'Source', 'Confidence']) {
      expect(within(table).getByRole('columnheader', { name: head })).toBeInTheDocument();
    }
    const first = await group('PC-14');
    expect(await within(first).findByText('Kestrel Robotics')).toBeInTheDocument();
    expect(within(first).getByText('Seats')).toBeInTheDocument();
    expect(within(first).getByText('60')).toBeInTheDocument();
    expect(within(first).getByText('85')).toBeInTheDocument();
    expect(within(first).getByText('64%')).toBeInTheDocument();
    expect(within(first).getByText('LinkedIn: 85 people list sales roles')).toBeInTheDocument();
    expect(within(first).getByRole('button', { name: 'Accept' })).toBeEnabled();
    expect(within(first).getByRole('button', { name: 'Reject' })).toBeEnabled();
  });

  it('shows nothing when no output waits', async () => {
    await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    await screen.findByRole('table', { name: 'Run history' });
    expect(screen.queryByRole('region', { name: 'Waiting for review' })).toBeNull();
  });

  it('drops an item whose proposal is no longer pending, even while /reviews still lists it', async () => {
    const p = mockReview.items.get('PC-15');
    if (!p) throw new Error('no PC-15');
    p.state = 'applied';
    p.version += 1;
    server.use(
      http.get('/api/v1/loops/L-1/reviews', () =>
        HttpResponse.json({
          items: ['PC-14', 'PC-15', 'PC-16'].map((proposal_ref) => ({
            proposal_ref,
            run_ref: 'L-1/run-12',
            kind: 'entity_patch',
          })),
        }),
      ),
    );
    await open('/loops/L-1');
    const panel = await section();
    await group('PC-14');
    expect(within(panel).queryByRole('rowgroup', { name: 'Proposal PC-15' })).toBeNull();
    expect(within(panel).getByTestId('review-count')).toHaveTextContent('2');
  });

  it('groups the rows of a proposal under one Accept and Reject', async () => {
    addPatch(19, [row('seats', '10', '20'), row('industry', 'Retail', 'Software')]);
    await open('/loops/L-1');
    const g = await group('PC-19');
    expect(within(g).getAllByRole('row')).toHaveLength(2);
    expect(within(g).getAllByRole('button', { name: 'Accept' })).toHaveLength(1);
    expect(within(g).getAllByRole('button', { name: 'Reject' })).toHaveLength(1);
    expect(within(g).getByText('Seats')).toBeInTheDocument();
    expect(within(g).getByText('Industry')).toBeInTheDocument();
  });

  it('reads Proposed from after, and says "edited from" the original when a reviewer changed it', async () => {
    addPatch(20, [row('seats', '60', '90', { edited: true, proposed: '85' })]);
    await open('/loops/L-1');
    const g = await group('PC-20');
    expect(within(g).getByText('90')).toBeInTheDocument();
    expect(within(g).getByText('edited from 85')).toBeInTheDocument();
    const plain = await group('PC-14');
    expect(within(plain).queryByText(/edited from/)).toBeNull();
  });

  it('shows names, never raw ids, for the target', async () => {
    await open('/loops/L-1');
    const g = await group('PC-14');
    expect(g.textContent).not.toMatch(/PC-14/);
  });
});

describe('Waiting for review: cards (D8)', () => {
  it('shows L-4s posts as cards with Approve and Discard and a character count, and no Edit', async () => {
    await open('/loops/L-4');
    const first = await card('PC-17');
    expect(within(first).getByText('LinkedIn')).toBeInTheDocument();
    expect(
      within(first).getByText(/Report generation is now about three times faster/),
    ).toBeVisible();
    expect(within(first).getByRole('button', { name: 'Approve' })).toBeEnabled();
    expect(within(first).getByRole('button', { name: 'Discard' })).toBeEnabled();
    expect(within(first).queryByRole('button', { name: 'Edit' })).toBeNull();
    expect(within(first).getByText(/\d+ characters/)).toBeInTheDocument();
    const second = await card('PC-18');
    expect(within(second).getByText('X')).toBeInTheDocument();
    expect(
      within(await section()).queryByRole('table', { name: 'Proposed field changes' }),
    ).toBeNull();
  });

  it('offers Edit only on a long text, not on a new entity or an outbound post', async () => {
    addMockLoopProposal(30, {
      class: 'long_text',
      kind: 'loops.text_edit',
      target_ref: 'N-4',
      source_ref: 'L-4/run-3',
      diff: { class: 'long_text', field: 'body', before_md: 'Old text', after_md: 'New **text**' },
    });
    addMockLoopProposal(31, {
      class: 'entity_create',
      kind: 'loops.entity_create',
      target_ref: null,
      base_version: null,
      source_ref: 'L-4/run-3',
      diff: {
        class: 'entity_create',
        entity_kind: 'note',
        fields: [{ label: 'Title', value: 'A new note', value_type: 'text' }],
      },
    });
    announceMockLoopProposal('L-4', 'PC-30');
    announceMockLoopProposal('L-4', 'PC-31');
    await open('/loops/L-4');
    expect(within(await card('PC-30')).getByRole('button', { name: 'Edit' })).toBeEnabled();
    expect(within(await card('PC-31')).queryByRole('button', { name: 'Edit' })).toBeNull();
    expect(within(await card('PC-31')).getByText('A new note')).toBeInTheDocument();
    expect(within(await card('PC-17')).queryByRole('button', { name: 'Edit' })).toBeNull();
  });
});

describe('Waiting for review: deciding (D8)', () => {
  it('accepts a proposal with If-Match, a new Idempotency-Key and no edits, and drops it at once', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    const g = await group('PC-14');
    await user.click(within(g).getByRole('button', { name: 'Accept' }));
    await waitFor(() => {
      expect(decisionOn('PC-14')).toHaveLength(1);
    });
    const request = decisionOn('PC-14')[0];
    expect(request?.path).toBe('/api/v1/review/proposals/PC-14:approve');
    expect(request?.ifMatch).toBe('"1"');
    expect(request?.idempotencyKey).toBeTruthy();
    expect(request?.body).toEqual({});
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-14' })).toBeNull();
    });
    expect(within(await section()).getByTestId('review-count')).toHaveTextContent('2');
    expect(await screen.findByText('Seats updated')).toBeInTheDocument();
  });

  it('rejects with a reason and a note', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    await user.click(within(await group('PC-15')).getByRole('button', { name: 'Reject' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reject this change' });
    const submit = within(dialog).getByRole('button', { name: 'Reject' });
    expect(submit).toBeDisabled();
    await user.selectOptions(
      within(dialog).getByRole('combobox', { name: 'Reason' }),
      'low_quality',
    );
    await user.type(
      within(dialog).getByRole('textbox', { name: /Note/ }),
      'Not what the page says',
    );
    await user.click(submit);
    await waitFor(() => {
      expect(decisionOn('PC-15')).toHaveLength(1);
    });
    const request = decisionOn('PC-15')[0];
    expect(request?.path).toBe('/api/v1/review/proposals/PC-15:reject');
    expect(request?.ifMatch).toBe('"1"');
    expect(request?.body).toEqual({ reason_code: 'low_quality', note: 'Not what the page says' });
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-15' })).toBeNull();
    });
    expect(await screen.findByText('Industry kept as is')).toBeInTheDocument();
  });

  it('after a 412 on reject, confirming again sends the refreshed version with the same reason and note', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    await user.click(within(await group('PC-15')).getByRole('button', { name: 'Reject' }));
    const dialog = await screen.findByRole('dialog', { name: 'Reject this change' });
    await user.selectOptions(
      within(dialog).getByRole('combobox', { name: 'Reason' }),
      'low_quality',
    );
    await user.type(
      within(dialog).getByRole('textbox', { name: /Note/ }),
      'Not what the page says',
    );
    // Someone else changed the proposal after it was read.
    const p = mockReview.items.get('PC-15');
    if (!p) throw new Error('no PC-15');
    p.version = 2;
    await user.click(within(dialog).getByRole('button', { name: 'Reject' }));
    await waitFor(() => {
      expect(decisionOn('PC-15')).toHaveLength(1);
    });
    expect(decisionOn('PC-15')[0]?.ifMatch).toBe('"1"');
    // The proposal is read again; the dialog stays open with the person's choice.
    await new Promise((r) => setTimeout(r, 300));
    const again = await screen.findByRole('dialog', { name: 'Reject this change' });
    expect(within(again).getByRole('combobox', { name: 'Reason' })).toHaveValue('low_quality');
    await user.click(within(again).getByRole('button', { name: 'Reject' }));
    await waitFor(() => {
      expect(decisionOn('PC-15')).toHaveLength(2);
    });
    expect(decisionOn('PC-15')[1]?.ifMatch).toBe('"2"');
    expect(decisionOn('PC-15')[1]?.body).toEqual({
      reason_code: 'low_quality',
      note: 'Not what the page says',
    });
  }, 20_000);

  it('approves a post and discards a draft with a reason', async () => {
    await open('/loops/L-4');
    const user = userEvent.setup();
    await user.click(within(await card('PC-17')).getByRole('button', { name: 'Approve' }));
    await waitFor(() => {
      expect(decisionOn('PC-17')[0]?.path).toBe('/api/v1/review/proposals/PC-17:approve');
    });
    expect(await screen.findByText('LinkedIn post approved')).toBeInTheDocument();
    await user.click(within(await card('PC-18')).getByRole('button', { name: 'Discard' }));
    const dialog = await screen.findByRole('dialog', { name: 'Discard this draft' });
    await user.selectOptions(
      within(dialog).getByRole('combobox', { name: 'Reason' }),
      'not_needed',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Discard' }));
    await waitFor(() => {
      expect(decisionOn('PC-18')[0]?.body).toEqual({ reason_code: 'not_needed' });
    });
    expect(await screen.findByText('X draft discarded')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Waiting for review' })).toBeNull();
    });
  });

  const longText = () => {
    addMockLoopProposal(30, {
      class: 'long_text',
      kind: 'loops.text_edit',
      target_ref: null,
      base_version: null,
      source_ref: 'L-4/run-3',
      diff: { class: 'long_text', field: 'body', before_md: 'Old text', after_md: 'New text' },
    });
    announceMockLoopProposal('L-4', 'PC-30');
  };

  it('edits a long text and Save and approve sends the edit', async () => {
    longText();
    await open('/loops/L-4');
    const user = userEvent.setup();
    const c = await card('PC-30');
    await user.click(within(c).getByRole('button', { name: 'Edit' }));
    const box = within(c).getByRole('textbox', { name: 'Edit text' });
    expect(box).toHaveValue('New text');
    await user.clear(box);
    await user.type(box, 'My own text');
    expect(within(c).queryByRole('button', { name: 'Approve' })).toBeNull();
    await user.click(within(c).getByRole('button', { name: 'Save and approve' }));
    await waitFor(() => {
      expect(decisionOn('PC-30')).toHaveLength(1);
    });
    expect(decisionOn('PC-30')[0]?.body).toEqual({ edits: { body: 'My own text' } });
    await waitFor(() => {
      expect(screen.queryByRole('article', { name: 'Proposal PC-30' })).toBeNull();
    });
  });

  it('on a 412 reads the proposal again, keeps the edit and approves on the new version', async () => {
    longText();
    await open('/loops/L-4');
    const user = userEvent.setup();
    const c = await card('PC-30');
    await user.click(within(c).getByRole('button', { name: 'Edit' }));
    const box = within(c).getByRole('textbox', { name: 'Edit text' });
    await user.clear(box);
    await user.type(box, 'My own text');
    const p = mockReview.items.get('PC-30');
    if (!p) throw new Error('no PC-30');
    p.version = 5;
    await user.click(within(c).getByRole('button', { name: 'Save and approve' }));
    await waitFor(() => {
      expect(decisionOn('PC-30')).toHaveLength(1);
    });
    expect(decisionOn('PC-30')[0]?.ifMatch).toBe('"1"');
    expect(
      await screen.findByText('This proposal changed while you were looking'),
    ).toBeInTheDocument();
    // The edit is still there, and the next try carries the version it read.
    const again = await card('PC-30');
    expect(within(again).getByRole('textbox', { name: 'Edit text' })).toHaveValue('My own text');
    await user.click(within(again).getByRole('button', { name: 'Save and approve' }));
    await waitFor(() => {
      expect(decisionOn('PC-30')).toHaveLength(2);
    });
    expect(decisionOn('PC-30')[1]?.ifMatch).toBe('"5"');
    expect(decisionOn('PC-30')[1]?.body).toEqual({ edits: { body: 'My own text' } });
    expect(decisionOn('PC-30')[1]?.idempotencyKey).not.toBe(decisionOn('PC-30')[0]?.idempotencyKey);
  });

  it('on a 409 proposal_stale shows the current value beside the proposed one and approves again with the target version', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    const g = await group('PC-14');
    mockReview.staleNext = true;
    await user.click(within(g).getByRole('button', { name: 'Accept' }));
    const again = await screen.findByRole('region', { name: 'Review again' });
    const table = within(again).getByRole('table', { name: 'Current and proposed values' });
    expect(within(table).getByText('60')).toBeInTheDocument();
    expect(within(table).getByText('85')).toBeInTheDocument();
    expect(await screen.findByRole('rowgroup', { name: 'Proposal PC-14' })).toBeInTheDocument();
    const first = decisionOn('PC-14')[0];
    await user.click(within(again).getByRole('button', { name: 'Approve against current' }));
    await waitFor(() => {
      expect(decisionOn('PC-14')).toHaveLength(2);
    });
    const second = decisionOn('PC-14')[1];
    expect(second?.body).toEqual({ target_version: 1 });
    expect(second?.ifMatch).toBe('"2"');
    expect(second?.idempotencyKey).not.toBe(first?.idempotencyKey);
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-14' })).toBeNull();
    });
  });

  it('an already decided proposal is dropped with a word', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    const g = await group('PC-16');
    const p = mockReview.items.get('PC-16');
    if (!p) throw new Error('no PC-16');
    // Someone decided it between the read and the click, without a version the page could see.
    p.state = 'rejected';
    await user.click(within(g).getByRole('button', { name: 'Accept' }));
    expect(await screen.findByText('Already decided')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-16' })).toBeNull();
    });
  });
});

describe('Waiting for review: other contexts and delayed feedback (D8)', () => {
  it('drops a proposal another reviewer decided when the notice arrives', async () => {
    startLoopsRealtime();
    await open('/loops/L-1');
    await group('PC-15');
    const p = mockReview.items.get('PC-15');
    if (!p) throw new Error('no PC-15');
    p.state = 'applied';
    p.version += 1;
    act(() => {
      emitNotify('user:me', { kind: 'review.proposal.applied' });
    });
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-15' })).toBeNull();
    });
    expect(within(await section()).getByTestId('review-count')).toHaveTextContent('2');
  });

  it('shows no decided item while Loops has not caught up, and reads the list count again after 3 s', async () => {
    mockLoops.feedbackDelayMs = 2500;
    await open('/loops/L-1');
    const user = userEvent.setup();
    const nav = await screen.findByRole('navigation', { name: 'Loops' });
    const rowOf = () => within(nav).getByRole('link', { name: /Enrich new CRM companies/ });
    await waitFor(() => {
      expect(rowOf()).toHaveTextContent('3');
    });
    await user.click(within(await group('PC-14')).getByRole('button', { name: 'Accept' }));
    await waitFor(() => {
      expect(screen.queryByRole('rowgroup', { name: 'Proposal PC-14' })).toBeNull();
    });
    // Loops' own count lags: the list still says 3 now, and the section already says 2.
    expect(within(await section()).getByTestId('review-count')).toHaveTextContent('2');
    await waitFor(
      () => {
        expect(rowOf()).toHaveTextContent('2');
      },
      { timeout: 6000 },
    );
    expect(within(await section()).getByTestId('review-count')).toHaveTextContent('2');
  }, 15000);
});

describe('Waiting for review: the keyboard (D8)', () => {
  const press = async (keys: string) => {
    await userEvent.keyboard(keys);
  };

  it('j and k move between proposals, a accepts and r asks for a reason', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    const first = await group('PC-14');
    await user.click(within(first).getByText('Seats'));
    expect(first).toHaveAttribute('data-selected', 'true');
    await press('j');
    const second = await group('PC-16');
    expect(second).toHaveAttribute('data-selected', 'true');
    expect(first).toHaveAttribute('data-selected', 'false');
    await press('k');
    expect(first).toHaveAttribute('data-selected', 'true');
    await press('j');
    await press('r');
    const dialog = await screen.findByRole('dialog', { name: 'Reject this change' });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await press('a');
    await waitFor(() => {
      expect(decisionOn('PC-16')[0]?.path).toBe('/api/v1/review/proposals/PC-16:approve');
    });
    expect(decisionOn('PC-14')).toHaveLength(0);
  });

  it('e edits a long text and does nothing on a field proposal', async () => {
    addMockLoopProposal(30, {
      class: 'long_text',
      kind: 'loops.text_edit',
      target_ref: null,
      base_version: null,
      source_ref: 'L-4/run-3',
      diff: { class: 'long_text', field: 'body', before_md: 'Old text', after_md: 'New text' },
    });
    announceMockLoopProposal('L-4', 'PC-30');
    await open('/loops/L-4');
    const user = userEvent.setup();
    const c = await card('PC-30');
    await user.click(within(c).getByText('New text'));
    await press('e');
    expect(await within(c).findByRole('textbox', { name: 'Edit text' })).toBeVisible();
  });

  it('e does nothing on a card that cannot be edited', async () => {
    await open('/loops/L-4');
    const user = userEvent.setup();
    const c = await card('PC-17');
    await user.click(within(c).getByText(/Report generation/));
    await press('e');
    expect(within(c).queryByRole('textbox')).toBeNull();
  });
});

describe('Waiting for review: Accept all like this, ⇧A (D8)', () => {
  const shiftA = () => userEvent.keyboard('{Shift>}A{/Shift}');

  it('takes the visible proposals of the one field at or above the threshold, after a confirmation that names them', async () => {
    addPatch(21, [row('headcount', '10', '12', { confidence: 0.9 })]);
    addPatch(22, [row('headcount', '20', '22', { confidence: 0.85 })], {
      target_ref: 'C-tessellate',
    });
    addPatch(23, [row('headcount', '30', '33', { confidence: 0.6 })]);
    addPatch(24, [row('headcount', '5', '6', { confidence: 0.95 }), row('industry', 'a', 'b')]);
    addPatch(25, [
      row('headcount', '7', '8', { confidence: 0.95 }),
      row('headcount', '9', '10', { confidence: 0.5 }),
    ]);
    await open('/loops/L-1');
    const user = userEvent.setup();
    await user.click(within(await group('PC-21')).getByText('Headcount'));
    await shiftA();
    const dialog = await screen.findByRole('dialog', { name: 'Accept these changes?' });
    expect(within(dialog).getAllByRole('listitem')).toHaveLength(2);
    expect(within(dialog).getAllByText('Headcount')).toHaveLength(2);
    expect(decisions()).toHaveLength(0);
    await user.click(within(dialog).getByRole('button', { name: 'Accept 2 changes' }));
    await waitFor(() => {
      expect(
        decisions()
          .map((r) => r.path)
          .sort(),
      ).toEqual([
        '/api/v1/review/proposals/PC-21:approve',
        '/api/v1/review/proposals/PC-22:approve',
      ]);
    });
    // The rest stays: below the threshold, two fields, mixed confidences.
    for (const key of ['PC-23', 'PC-24', 'PC-25']) {
      expect(screen.getByRole('rowgroup', { name: `Proposal ${key}` })).toBeInTheDocument();
    }
  });

  it('does nothing on a proposal with two fields or with mixed confidences', async () => {
    addPatch(24, [row('headcount', '5', '6', { confidence: 0.95 }), row('industry', 'a', 'b')]);
    addPatch(25, [
      row('headcount', '7', '8', { confidence: 0.95 }),
      row('headcount', '9', '10', { confidence: 0.5 }),
    ]);
    await open('/loops/L-1');
    const user = userEvent.setup();
    await user.click(within(await group('PC-24')).getByText('Industry'));
    await shiftA();
    await user.click(within(await group('PC-25')).getAllByText('Headcount')[0] as HTMLElement);
    await shiftA();
    expect(screen.queryByRole('dialog', { name: 'Accept these changes?' })).toBeNull();
    expect(decisions()).toHaveLength(0);
  });

  it('does nothing below the threshold', async () => {
    await open('/loops/L-1');
    const user = userEvent.setup();
    await user.click(within(await group('PC-14')).getByText('Seats'));
    await shiftA();
    expect(screen.queryByRole('dialog', { name: 'Accept these changes?' })).toBeNull();
    expect(decisions()).toHaveLength(0);
  });

  it('never takes an outbound post, even a confident one on a loop with a threshold', async () => {
    addMockLoopProposal(26, {
      class: 'outbound_action',
      kind: 'loops.post_draft',
      target_ref: null,
      base_version: null,
      confidence: 0.99,
      diff: { class: 'outbound_action', channel: 'X', text: 'A confident post' },
    });
    announceMockLoopProposal('L-1', 'PC-26');
    await open('/loops/L-1');
    const user = userEvent.setup();
    await user.click(within(await card('PC-26')).getByText('A confident post'));
    await shiftA();
    expect(screen.queryByRole('dialog', { name: 'Accept these changes?' })).toBeNull();
    expect(decisions()).toHaveLength(0);
  });

  it('does nothing on a loop that does not apply above a threshold', async () => {
    await open('/loops/L-4');
    const user = userEvent.setup();
    await user.click(within(await card('PC-17')).getByText(/Report generation/));
    await shiftA();
    expect(screen.queryByRole('dialog', { name: 'Accept these changes?' })).toBeNull();
    expect(decisions()).toHaveLength(0);
  });
});
