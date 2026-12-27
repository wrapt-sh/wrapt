import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import type { PrLinkView } from '../types';
import { PrChip } from './PrChip';

const pr = (
  number: number,
  state: PrLinkView['state'],
  extra: Partial<PrLinkView> = {},
): PrLinkView => ({
  id: `0190c000-0000-7000-8000-${String(number).padStart(12, '0')}`,
  repo: 'acme/app',
  number,
  url: `https://github.example/acme/app/pull/${String(number)}`,
  head_branch: `feature/change-${String(number)}`,
  state,
  draft: false,
  status: extra.draft && state === 'open' ? 'draft' : state,
  checks: { total: 0, failed: 0, pending: 0 },
  ...extra,
});
const FAILED: Partial<PrLinkView> = {
  status: 'checks_failed',
  checks: { total: 9, failed: 2, pending: 0 },
};
const PENDING: Partial<PrLinkView> = {
  status: 'checks_pending',
  checks: { total: 9, failed: 0, pending: 3 },
};
const READY: Partial<PrLinkView> = { status: 'ready', checks: { total: 9, failed: 0, pending: 0 } };
const REPOS = [{ repo: 'acme/app', base_branch: 'main' }];

describe('PrChip', () => {
  it('renders nothing without pull requests', () => {
    const { container } = render(<PrChip pullRequests={[]} repos={REPOS} />);
    expect(container).toBeEmptyDOMElement();
  });

  it.each([
    ['Draft', pr(7, 'open', { draft: true }), 'text-fg-3'],
    ['Open', pr(7, 'open'), ''],
    ['Merged', pr(7, 'merged'), 'text-pr-merged'],
    ['Closed', pr(7, 'closed'), 'text-bad'],
    ['Checks failed', pr(7, 'open', FAILED), 'text-bad'],
    ['Checks running', pr(7, 'open', PENDING), 'text-warn-ink'],
    ['Ready to merge', pr(7, 'open', READY), 'text-good'],
  ])('shows the %s state', (label, one, tone) => {
    render(<PrChip pullRequests={[one]} repos={REPOS} />);
    const name = `Pull request #7: ${label}${label === 'Ready to merge' ? ' · Checks passed' : ''}`;
    const chip = screen.getByRole('button', { name });
    expect(chip).toHaveAttribute('title', name);
    expect(chip).toHaveAttribute('aria-haspopup', 'dialog');
    expect(chip).toHaveTextContent('#7');
    const icon = chip.querySelector('svg');
    if (tone) expect(icon).toHaveClass(tone);
    else expect(icon?.getAttribute('class')).not.toMatch(/text-(good|pr-merged|bad|fg-3)/);
  });

  it('shows the most relevant pull request', () => {
    render(
      <PrChip pullRequests={[pr(1, 'open'), pr(2, 'merged'), pr(3, 'closed')]} repos={REPOS} />,
    );
    expect(screen.getByRole('button', { name: 'Pull request #1: Open' })).toBeInTheDocument();
  });

  it('opens a popover with the branches and a GitHub link', async () => {
    render(<PrChip pullRequests={[pr(5, 'open', { draft: true })]} repos={REPOS} />);
    const chip = screen.getByRole('button', { name: /Pull request #5/ });
    expect(chip).toHaveAttribute('aria-expanded', 'false');
    await userEvent.click(chip);
    expect(chip).toHaveAttribute('aria-expanded', 'true');
    const dialog = await screen.findByRole('dialog', { name: 'Pull request #5' });
    expect(within(dialog).getByText('Draft')).toBeInTheDocument();
    expect(within(dialog).getByText('feature/change-5 → main')).toBeInTheDocument();
    const link = within(dialog).getByRole('link', { name: 'Open on GitHub' });
    expect(link).toHaveAttribute('href', 'https://github.example/acme/app/pull/5');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noreferrer');
  });

  it('shows only the head branch when the base is unknown, and no row without a head', async () => {
    render(
      <PrChip pullRequests={[pr(1, 'merged', { head_branch: null }), pr(2, 'open')]} repos={[]} />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Pull request #2/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    expect(within(dialog).getByText('feature/change-2')).toBeInTheDocument();
    expect(within(dialog).queryByText(/feature\/change-1/)).toBeNull();
    expect(within(dialog).queryByText(/→/)).toBeNull();
  });

  it('lists every pull request in order, each with its state and link', async () => {
    render(
      <PrChip
        pullRequests={[pr(1, 'closed'), pr(2, 'merged'), pr(3, 'open', { draft: true })]}
        repos={REPOS}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Pull request #3/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    const sections = within(dialog).getAllByRole('region');
    expect(sections.map((s) => s.getAttribute('aria-label'))).toEqual([
      'Pull request #3',
      'Pull request #2',
      'Pull request #1',
    ]);
    const states = ['Draft', 'Merged', 'Closed'];
    sections.forEach((section, i) => {
      expect(within(section).getByText(states[i] ?? '')).toBeInTheDocument();
      const n = 3 - i;
      expect(within(section).getByRole('link', { name: 'Open on GitHub' })).toHaveAttribute(
        'href',
        `https://github.example/acme/app/pull/${String(n)}`,
      );
    });
    expect(within(dialog).getAllByRole('separator')).toHaveLength(2);
  });

  it('names the repository when the pull requests span several', async () => {
    render(
      <PrChip
        pullRequests={[pr(12, 'open', { repo: 'acme/docs' }), pr(4, 'open')]}
        repos={[...REPOS, { repo: 'acme/docs', base_branch: 'develop' }]}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Pull request #4/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    expect(within(dialog).getByText('acme/docs #12')).toBeInTheDocument();
    expect(within(dialog).getByText('acme/app #4')).toBeInTheDocument();
    expect(within(dialog).getByText('feature/change-12 → develop')).toBeInTheDocument();
  });

  it('keeps a long list inside the viewport and scrolls it (mockup `.thp`)', async () => {
    const many = Array.from({ length: 12 }, (_, i) => pr(i + 1, 'closed'));
    render(<PrChip pullRequests={many} repos={REPOS} />);
    await userEvent.click(screen.getByRole('button', { name: /Pull request #12/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    expect(dialog).toHaveClass('max-h-[min(560px,70vh)]', 'overflow-y-auto');
    expect(within(dialog).getAllByRole('link', { name: 'Open on GitHub' })).toHaveLength(12);
  });

  it.each([
    ['failed', FAILED, '2 of 9 checks failed'],
    ['ready', READY, 'All 9 checks passed'],
    ['pending', PENDING, '3 of 9 checks running'],
  ])('shows the checks row of a %s pull request above the branch', async (_name, extra, text) => {
    render(<PrChip pullRequests={[pr(8, 'open', extra)]} repos={REPOS} />);
    await userEvent.click(screen.getByRole('button', { name: /Pull request #8/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull request #8' });
    const row = within(dialog).getByText(text).parentElement;
    expect(row?.querySelector('svg')).toHaveAttribute('width', '14');
    const branch = within(dialog).getByText('feature/change-8 → main');
    expect(row?.compareDocumentPosition(branch) ?? 0).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it('shows no checks row for an open pull request, or a draft without checks', async () => {
    render(<PrChip pullRequests={[pr(1, 'open', { draft: true }), pr(2, 'open')]} repos={REPOS} />);
    await userEvent.click(screen.getByRole('button', { name: /Pull request #2/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    expect(within(dialog).queryByText(/checks? (failed|passed|running|pass)/i)).toBeNull();
  });

  // The mockup's draft #429 ("Checks pass") and merged #412 ("Merged into
  // staging").
  it("shows a draft's checks and the branch a merged pull request went into", async () => {
    render(
      <PrChip
        pullRequests={[
          pr(1, 'merged', { base_ref: 'staging' }),
          pr(2, 'open', { draft: true, checks: { total: 9, failed: 0, pending: 0 } }),
        ]}
        repos={REPOS}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Pull request #2/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    const [draft, merged] = within(dialog).getAllByRole('region');
    expect(within(draft as HTMLElement).getByText('Checks pass')).toBeInTheDocument();
    const into = within(merged as HTMLElement).getByText('Merged into staging').parentElement;
    expect(into?.querySelector('svg')).toHaveClass('text-pr-merged');
  });

  // The popover names the pull request's own base, not the repository's.
  it("names the pull request's base branch, else the repository's", async () => {
    render(
      <PrChip
        pullRequests={[pr(1, 'merged', { base_ref: 'release/1.2' }), pr(2, 'open')]}
        repos={REPOS}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: /Pull request #2/ }));
    const dialog = await screen.findByRole('dialog', { name: 'Pull requests' });
    expect(within(dialog).getByText('feature/change-1 → release/1.2')).toBeInTheDocument();
    expect(within(dialog).getByText('feature/change-2 → main')).toBeInTheDocument();
  });
});
