import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApprovalCard } from './ApprovalCard';
import type { ApprovalRow } from './timeline';

const resolveApproval = vi.fn();

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  PersonName: ({ userId }: { userId: string }) => <span>{`Person ${userId}`}</span>,
  useWriteState: () => ({ disabled: false }),
  guardedMutationFn: <A extends unknown[], R>(fn: (...args: A) => R) => fn,
}));
vi.mock('../requests', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../requests')>()),
  resolveApproval: (...args: unknown[]) => resolveApproval(...args) as unknown,
}));
vi.mock('../hooks/use-thread-actions', () => ({ reportFailure: vi.fn() }));

const PLAN = '## Plan\n\n1. Read the page.\n2. Move the toggle.';

const row = (extra: Partial<ApprovalRow> = {}): ApprovalRow =>
  ({
    kind: 'approval',
    approvalId: 'ap-1',
    approvalKind: 'plan',
    callId: undefined,
    tool: undefined,
    details: { plan_md: PLAN },
    status: 'pending',
    decision: undefined,
    decidedBy: undefined,
    message: undefined,
    ...extra,
  }) as unknown as ApprovalRow;

function show(r: ApprovalRow, canAnswer = true) {
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ApprovalCard row={r} threadKey="TH-1" canAnswer={canAnswer} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  resolveApproval.mockReset().mockResolvedValue({});
});
afterEach(cleanup);

describe('the plan approval card (TC5)', () => {
  it('shows the question, the plan as Markdown and the hint', () => {
    show(row());
    const card = screen.getByRole('group', { name: 'Plan' });
    expect(card).toHaveTextContent('Start on this plan?');
    expect(screen.getByRole('heading', { name: 'Plan' })).toBeInTheDocument();
    expect(screen.getByText('Move the toggle.')).toBeInTheDocument();
    expect(card).toHaveTextContent('or reply below');
  });

  it("is the mockup's ask card: warning-tinted, the plan and the buttons under the question", () => {
    show(row());
    const card = screen.getByRole('group', { name: 'Plan' });
    // mockup/threads.css `.th-ask`: the warning colour mixed into the border and the background.
    expect(card.className).toContain('border-[color-mix(in_oklab,var(--warn)_55%,var(--line))]');
    expect(card.className).toContain('bg-[color-mix(in_oklab,var(--warn)_8%,var(--surface))]');
    // `.th-ask-a`: indented 21px, past the question's icon.
    const body = card.querySelector('[data-ask-body]');
    expect(body?.className).toContain('pl-[21px]');
    expect(body).toContainElement(screen.getByRole('button', { name: 'Start on this plan' }));
    expect(body).toContainElement(screen.getByText('Move the toggle.'));
  });

  it('Start on this plan posts allow_once', async () => {
    show(row());
    await userEvent.click(screen.getByRole('button', { name: 'Start on this plan' }));
    await waitFor(() => {
      expect(resolveApproval).toHaveBeenCalledTimes(1);
    });
    expect(resolveApproval.mock.calls[0]?.slice(0, 3)).toEqual([
      'TH-1',
      'ap-1',
      { decision: 'allow_once' },
    ]);
  });

  it('Keep planning opens a note box and posts deny with the note', async () => {
    show(row());
    await userEvent.click(screen.getByRole('button', { name: 'Keep planning' }));
    await userEvent.type(
      screen.getByRole('textbox', { name: 'Note for the agent' }),
      ' Add tests ',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Keep planning' }));
    await waitFor(() => {
      expect(resolveApproval).toHaveBeenCalledTimes(1);
    });
    expect(resolveApproval.mock.calls[0]?.[2]).toEqual({
      decision: 'deny',
      message: 'Add tests',
    });
  });

  it('an empty note sends no message', async () => {
    show(row());
    await userEvent.click(screen.getByRole('button', { name: 'Keep planning' }));
    await userEvent.click(screen.getByRole('button', { name: 'Keep planning' }));
    await waitFor(() => {
      expect(resolveApproval).toHaveBeenCalledTimes(1);
    });
    expect(resolveApproval.mock.calls[0]?.[2]).toEqual({ decision: 'deny' });
  });

  it('reads Cancelled when the driver cancelled it, not Kept planning', () => {
    show(row({ status: 'resolved', decision: 'deny', message: 'Approval cancelled' }));
    const card = screen.getByRole('group', { name: 'Plan' });
    expect(card).toHaveTextContent('Cancelled');
    expect(card).not.toHaveTextContent('Kept planning');
  });

  it('reads Started on this plan by a person once allowed', () => {
    show(row({ status: 'resolved', decision: 'allow_once', decidedBy: 'maya' }));
    expect(screen.getByText(/Started on this plan by/)).toHaveTextContent('Person maya');
    expect(screen.queryByRole('button', { name: 'Start on this plan' })).toBeNull();
  });

  it('reads Kept planning with the note', () => {
    show(row({ status: 'resolved', decision: 'deny', decidedBy: 'maya', message: 'Add tests' }));
    expect(screen.getByText('Kept planning: Add tests')).toBeInTheDocument();
  });

  it('is read-only for a viewer', () => {
    show(row(), false);
    expect(screen.queryByRole('button', { name: 'Start on this plan' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Keep planning' })).toBeNull();
    expect(screen.getByText(/Waiting for the owner or a collaborator/)).toBeInTheDocument();
  });

  it('leaves the tool card as it was', () => {
    show(
      row({
        approvalKind: 'tool',
        tool: 'Bash',
        details: { tool: 'Bash', command: 'git push' },
      }),
    );
    expect(screen.getByRole('group', { name: 'Allow Bash?' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Allow once' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Allow for this thread' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Deny…' })).toBeInTheDocument();
  });
});
