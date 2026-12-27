import { configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes } from '@/mocks/notes';
import { mockReview } from '@/mocks/review';
import { open, openAgentEdits, queryClient, setupNotesWorld } from './harness';

/*
 * The Agent edits tab (WK2b F1, D11): proposed edits with their diffs, decisions, applied edits and
 * reverts. The editor mounts too; none of the tests types into it.
 */
setupNotesWorld();
beforeAll(() => {
  configure({ asyncUtilTimeout: 8000 });
  vi.setConfig({ testTimeout: 20_000 });
});

const MAYA = MOCK_USERS[0]?.user.display_name ?? '';

async function openPanel(url = '/notes/N-4') {
  const user = userEvent.setup();
  const view = await open(url);
  await openAgentEdits(user);
  return { user, view };
}
const proposed = () => screen.findByRole('region', { name: 'Proposed edits' });
const applied = () => screen.findByRole('region', { name: 'Applied edits' });
const proposalRow = async (key: string) =>
  within(await proposed()).findByRole('article', { name: `Proposal ${key}` });
const editRow = async (name: RegExp | string) =>
  within(await applied()).findByRole('article', { name });
const posts = () => mockReview.requests.filter((r) => r.method === 'POST');

describe('the panel is lazy and gated', () => {
  it('asks the review API only after the tab is opened', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    expect(mockReview.requests).toEqual([]);
    await openAgentEdits(user);
    await proposalRow('PC-12');
    expect(mockReview.requests.some((r) => r.path === '/api/v1/review/proposals')).toBe(true);
  });
});

describe('proposed edits (D11)', () => {
  it('lists without a diff and loads each row’s detail; the row shows who, why and the diff', async () => {
    await openPanel();
    const row = await proposalRow('PC-12');
    expect(await within(row).findByRole('region', { name: 'Change' })).toBeInTheDocument();
    expect(mockReview.requests.map((r) => r.path)).toContain('/api/v1/review/proposals/PC-12');
    expect(within(row).getByRole('img', { name: 'Claude Code' })).toBeInTheDocument();
    expect(row).toHaveTextContent(`Claude Code in TH-2 for ${MAYA}`);
    expect(within(row).getByRole('link', { name: 'TH-2' })).toHaveAttribute('href', '/r/TH-2');
    expect(within(row).getByRole('link', { name: 'PC-12' })).toBeInTheDocument();
    expect(row).toHaveTextContent('Tom confirmed it');
    expect(row).toHaveTextContent('(confirmed by Tom)');
  });

  it('keeps the loading, failed and redacted states apart, and decisions off until loaded', async () => {
    let release!: () => void;
    mockReview.holdDetail = new Promise<void>((resolve) => {
      release = resolve;
    });
    await openPanel();
    const row = await proposalRow('PC-12');
    expect(await within(row).findByText('Loading the change…')).toBeVisible();
    expect(within(row).getByRole('button', { name: 'Approve' })).toBeDisabled();
    expect(within(row).getByRole('button', { name: 'Reject' })).toBeDisabled();
    release();
    expect(await within(row).findByRole('region', { name: 'Change' })).toBeVisible();
    expect(within(row).getByRole('button', { name: 'Approve' })).toBeEnabled();
    expect(within(row).queryByText('Loading the change…')).toBeNull();
  });

  it('shows "Could not load the change" with Retry, which loads it', async () => {
    mockReview.failDetail.set('PC-12', 500);
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    expect(await within(row).findByText('Could not load the change')).toBeVisible();
    expect(within(row).getByRole('button', { name: 'Approve' })).toBeDisabled();
    mockReview.failDetail.clear();
    await user.click(within(row).getByRole('button', { name: 'Retry' }));
    expect(await within(row).findByRole('region', { name: 'Change' })).toBeVisible();
  });

  it('shows "You cannot see this change" for a redacted proposal', async () => {
    const p = mockReview.items.get('PC-12');
    if (p) p.redacted = true;
    await openPanel();
    const row = await proposalRow('PC-12');
    expect(await within(row).findByText('You cannot see this change')).toBeVisible();
    expect(within(row).queryByRole('region', { name: 'Change' })).toBeNull();
    expect(within(row).getByRole('button', { name: 'Approve' })).toBeDisabled();
  });

  it('approves with If-Match "<version>" and target_version, then lists the applied edit', async () => {
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    await within(row).findByRole('region', { name: 'Change' });
    const before = mockNotes.notes.get('N-4')?.version;
    await user.click(within(row).getByRole('button', { name: 'Approve' }));
    await waitFor(() => {
      expect(screen.queryByRole('article', { name: 'Proposal PC-12' })).toBeNull();
    });
    expect(posts()).toHaveLength(1);
    expect(posts()[0]).toMatchObject({
      path: '/api/v1/review/proposals/PC-12:approve',
      ifMatch: '"1"',
      body: { target_version: 1 },
    });
    expect(mockNotes.notes.get('N-4')?.version).toBeGreaterThan(before ?? 0);
    expect(await within(await applied()).findAllByRole('article')).toHaveLength(3);
  });

  it('rejects with If-Match and a reason code, and an optional note', async () => {
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    await within(row).findByRole('region', { name: 'Change' });
    await user.click(within(row).getByRole('button', { name: 'Reject' }));
    await user.selectOptions(within(row).getByLabelText('Reason'), 'not_needed');
    await user.type(within(row).getByLabelText('Note (optional)'), 'Already in the page.');
    await user.click(within(row).getByRole('button', { name: 'Reject proposal' }));
    await waitFor(() => {
      expect(screen.queryByRole('article', { name: 'Proposal PC-12' })).toBeNull();
    });
    expect(posts()[0]).toMatchObject({
      path: '/api/v1/review/proposals/PC-12:reject',
      ifMatch: '"1"',
      body: { reason_code: 'not_needed', note: 'Already in the page.' },
    });
  });

  it('offers SV8b’s five reasons', async () => {
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    await within(row).findByRole('region', { name: 'Change' });
    await user.click(within(row).getByRole('button', { name: 'Reject' }));
    const options = within(within(row).getByLabelText('Reason')).getAllByRole('option');
    expect(options.map((o) => o.getAttribute('value'))).toEqual([
      'wrong',
      'low_quality',
      'not_needed',
      'duplicate',
      'other',
    ]);
  });

  it('explains 409 proposal_stale and keeps the proposal', async () => {
    mockReview.staleNext = true;
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    await within(row).findByRole('region', { name: 'Change' });
    await user.click(within(row).getByRole('button', { name: 'Approve' }));
    expect(await within(row).findByRole('alert')).toHaveTextContent(
      'This proposal no longer applies: the page changed. Ask the agent to redo it.',
    );
    expect(within(row).getByRole('button', { name: 'Approve' })).toBeEnabled();
  });

  it('reloads the detail on 412 and asks again', async () => {
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    await within(row).findByRole('region', { name: 'Change' });
    const p = mockReview.items.get('PC-12');
    if (p) p.version = 4; // someone else touched it meanwhile
    await user.click(within(row).getByRole('button', { name: 'Approve' }));
    expect(await within(row).findByRole('alert')).toHaveTextContent(
      'This proposal changed while you were looking. Check it and decide again.',
    );
    await waitFor(() => {
      expect(
        mockReview.requests.filter((r) => r.path === '/api/v1/review/proposals/PC-12'),
      ).toHaveLength(2);
    });
    await user.click(within(row).getByRole('button', { name: 'Approve' }));
    await waitFor(() => {
      expect(screen.queryByRole('article', { name: 'Proposal PC-12' })).toBeNull();
    });
    expect(posts().map((r) => r.ifMatch)).toEqual(['"1"', '"4"']);
  });

  it('keeps the server’s detail for other failures', async () => {
    const { user } = await openPanel();
    const row = await proposalRow('PC-12');
    await within(row).findByRole('region', { name: 'Change' });
    const p = mockReview.items.get('PC-12');
    if (p) p.state = 'withdrawn';
    await user.click(within(row).getByRole('button', { name: 'Approve' }));
    expect(await within(row).findByRole('alert')).toHaveTextContent('The proposal is withdrawn.');
  });
});

describe('applied edits (D11)', () => {
  it('names the person an agent acts for from the directory, and says so when the caller cannot see them', async () => {
    const edit = mockNotes.edits.find((e) => e.source_ref === 'TH-1');
    if (edit?.on_behalf_of == null) throw new Error('fixture TH-1');
    edit.on_behalf_of = '0192f3a0-0000-7000-8000-0000000000ff';
    await openPanel();
    const row = await editRow(/TH-1/);
    expect(await within(row).findByText('Unknown person')).toBeVisible();
    expect(row).not.toHaveTextContent('Teammate');
  });

  it('shows the attribution, counts and time of a direct edit', async () => {
    const edit = mockNotes.edits.find((e) => e.source_ref === 'TH-1');
    if (edit == null) throw new Error('fixture TH-1');
    await openPanel();
    const row = await editRow(/TH-1/);
    expect(row).toHaveTextContent(`Agent in TH-1 for ${MAYA} edited 3 blocks`);
    expect(row).toHaveTextContent('1 changed, 2 inserted');
    expect(within(row).getByRole('link', { name: 'TH-1' })).toBeInTheDocument();
    expect(within(row).getByRole('button', { name: 'Revert this edit' })).toBeEnabled();
    // The fixtures sit at a fixed date, so the wording ("25 minutes ago", "yesterday", "2 days ago")
    // depends on when the test runs: compare against the formatter instead of a fixed suffix.
    const when = row.querySelector(`time[datetime="${edit.created_at}"]`);
    expect(when).not.toBeNull();
    // A past relative time ("25 minutes ago", "yesterday", "3 days ago"); the module's formatter is
    // not imported here (tests outside src/modules may not reach into a module).
    expect(when?.textContent).toMatch(/^(just now|yesterday|\d+ (minute|hour|day)s? ago)$/);
    expect(when).toBeVisible();
  });

  it('reverts a direct edit and says how many blocks', async () => {
    const { user } = await openPanel();
    const row = await editRow(/TH-1/);
    await user.click(within(row).getByRole('button', { name: 'Revert this edit' }));
    expect(await within(row).findByText('Reverted 1 block')).toBeVisible();
    expect(mockNotes.writes.at(-1)).toMatchObject({
      path: expect.stringMatching(/\/notes\/N-4\/edits\/.+:revert$/) as string,
    });
  });

  it('lists the blocks a revert kept as they are, in a pre', async () => {
    mockNotes.revertConflict = true;
    const { user } = await openPanel();
    const row = await editRow(/TH-1/);
    await user.click(within(row).getByRole('button', { name: 'Revert this edit' }));
    expect(await within(row).findByText(/Changed since the edit; kept as is/)).toBeVisible();
    const pre = row.querySelector('pre');
    expect(pre).toHaveTextContent('Someone changed this paragraph after the edit.');
    expect(within(row).queryByText('Reverted 1 block')).toBeNull();
  });

  it('shows "Already reverted" for an edit reverted elsewhere', async () => {
    const { user } = await openPanel();
    const row = await editRow(/TH-1/);
    const edit = mockNotes.edits.find((e) => e.source_ref === 'TH-1');
    if (edit) edit.reverted_at = new Date().toISOString();
    // A stale list still offers the revert; the server answers 409.
    await user.click(within(row).getByRole('button', { name: 'Revert this edit' }));
    expect(await within(row).findByText('Already reverted')).toBeVisible();
  });

  it('shows an edit applied through a proposal with its diff, collapsed until opened', async () => {
    const { user } = await openPanel();
    const row = await editRow(/PC-13/);
    expect(row).toHaveTextContent('Agent in TH-2');
    expect(within(row).getByRole('link', { name: 'PC-13' })).toBeInTheDocument();
    expect(within(row).queryByRole('region', { name: 'Change' })).toBeNull();
    expect(within(row).queryByRole('button', { name: 'Revert this edit' })).toBeNull();
    await user.click(within(row).getByRole('button', { name: 'Show the change' }));
    expect(await within(row).findByRole('region', { name: 'Change' })).toBeVisible();
    expect(row).toHaveTextContent('audit history');
  });

  it('approve, applied, revert: PC-n:revert with the detail’s If-Match, and the page refetches', async () => {
    const { user } = await openPanel();
    const pending = await proposalRow('PC-12');
    await within(pending).findByRole('region', { name: 'Change' });
    await user.click(within(pending).getByRole('button', { name: 'Approve' }));
    const row = await editRow(/PC-12/);
    await user.click(within(row).getByRole('button', { name: 'Show the change' }));
    await within(row).findByRole('region', { name: 'Change' });
    await user.click(within(row).getByRole('button', { name: 'Revert' }));
    expect(await within(row).findByText('Reverted')).toBeVisible();
    const revert = posts().find((r) => r.path.endsWith('PC-12:revert'));
    // approved (2) and applied (3): the detail read after approval carries version 3.
    expect(revert).toMatchObject({ ifMatch: '"3"' });
    expect(mockNotes.edits.find((e) => e.proposal === 'PC-12')?.reverted_at).not.toBeNull();
    // The page refetches: its cached version follows the revert.
    await waitFor(() => {
      expect(
        queryClient.getQueryData<{ version: number }>(['notes', 'entity', 'N-4'])?.version,
      ).toBe(mockNotes.notes.get('N-4')?.version);
    });
  });

  it('on 409 revert_conflict lists the blocks and changes nothing', async () => {
    mockReview.revertConflict = true;
    const { user } = await openPanel();
    const row = await editRow(/PC-13/);
    await user.click(within(row).getByRole('button', { name: 'Revert' }));
    expect(await within(row).findByRole('alert')).toHaveTextContent(
      'This edit cannot be reverted: blocks it changed were edited since.',
    );
    expect(row.querySelector('pre')).toHaveTextContent(
      'Someone changed this paragraph after the edit.',
    );
    expect(mockReview.items.get('PC-13')?.state).toBe('applied');
    expect(mockNotes.edits.find((e) => e.proposal === 'PC-13')?.reverted_at).toBeNull();
  });

  it('sends a direct revert of a proposal-backed edit to its proposal when the server names it', async () => {
    const edit = mockNotes.edits.find((e) => e.proposal === 'PC-13');
    if (edit) {
      edit.proposal = null; // the list does not name it; the server's 409 does
      edit.revertable = true;
    }
    const { user } = await openPanel();
    const row = await editRow(/TH-2/);
    if (edit) edit.proposal = 'PC-13';
    await user.click(within(row).getByRole('button', { name: 'Revert this edit' }));
    expect(await within(row).findByRole('button', { name: 'Revert' })).toBeVisible();
    expect(within(row).getByRole('link', { name: 'PC-13' })).toBeInTheDocument();
  });
});
