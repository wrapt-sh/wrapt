import { act, cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { commitChange } from '@/mocks/realtime';
import { mockThreads } from '@/mocks/threads';
import { open, setupThreadsWorld, startRealtime } from './harness';

// The real renderer needs a browser (custom elements, workers); the stories cover it.
vi.mock('@/modules/threads/chat/FileDiff', () => ({
  default: ({ patch, path }: { patch: string; path: string }) => (
    <div role="region" aria-label={`Changes in ${path}`}>
      {patch.split('\n')[0]}
    </div>
  ),
}));

/*
 * The conversation rows over the real route tree and the mock thread world (AG6b D3): user and
 * agent messages, tool and file cards, the plan, approvals, the system cards and the provisioning
 * list.
 */
setupThreadsWorld();

const conversation = async () => screen.findByRole('region', { name: 'Conversation' });
const TOM = 1;
const INES = 3;

describe('messages', () => {
  it('shows the user message with the person name, the time and a chip for [[T-205]]', async () => {
    await open('/threads/TH-1');
    const region = await conversation();
    expect(await within(region).findByText(/Northwind asked for this on Friday/)).toBeVisible();
    expect(await within(region).findAllByText('Maya Lind')).not.toHaveLength(0);
    const chip = await within(region).findAllByText(/T-205/);
    expect(chip.length).toBeGreaterThan(0);
  });

  it('renders a first message stored as a blob (text_ref)', async () => {
    mockThreads.blobs.set(
      'first-msg',
      'Please read [[T-205]] and the **whole** brief from the blob.',
    );
    const rec = mockThreads.threads.get('TH-1');
    const first = rec?.events.find((e) => e.kind === 'message.user');
    if (first) first.data = { text_ref: 'blob:first-msg', by: MOCK_USERS[0]?.user.id ?? '' };
    await open('/threads/TH-1');
    const region = await conversation();
    expect(await within(region).findByText(/the blob\./)).toBeVisible();
    expect(within(region).queryByText('Loading the message…')).toBeNull();
    expect(within(region).getByText('whole').tagName).toBe('STRONG');
  });

  it('says so when the blob of a message cannot be loaded', async () => {
    const rec = mockThreads.threads.get('TH-1');
    const first = rec?.events.find((e) => e.kind === 'message.user');
    if (first) first.data = { text_ref: 'blob:missing', by: MOCK_USERS[0]?.user.id ?? '' };
    await open('/threads/TH-1');
    const region = await conversation();
    expect(await within(region).findByText('Could not load the message.')).toBeVisible();
  });

  it('shows the agent message as Markdown with a code block', async () => {
    await open('/threads/TH-1');
    const region = await conversation();
    await within(region).findByText(/Renderer done and tested/);
    expect(region.querySelector('pre code')).not.toBeNull();
    expect(within(region).getAllByText('Claude Code').length).toBeGreaterThan(0);
  });

  it('keeps reasoning collapsed', async () => {
    await open('/threads/TH-1');
    const region = await conversation();
    const summary = await within(region).findByText('Reasoning');
    const details = summary.closest('details');
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
  });

  it('labels a console-origin message "in console"', async () => {
    const rec = mockThreads.threads.get('TH-1');
    const first = rec?.events.find((e) => e.kind === 'message.agent');
    if (first) first.origin = 'console';
    await open('/threads/TH-1');
    const region = await conversation();
    expect((await within(region).findAllByText('in console')).length).toBeGreaterThan(0);
  });
});

describe('tool cards', () => {
  it('shows the module label, the call and the result, and opens the output', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const region = await conversation();
    const call = await within(region).findByText(
      'meetings.search("quality check PR comment", company="Northwind")',
    );
    const card = call.closest('details');
    expect(card).not.toBeNull();
    expect(within(card as HTMLElement).getByText('Meetings')).toBeVisible();
    expect(within(card as HTMLElement).getByText('1 meeting, 3 matches')).toBeVisible();
    await user.click(call);
    expect(await within(card as HTMLElement).findByLabelText('Output')).toHaveTextContent(
      /Northwind: pilot week 3/,
    );
  });

  it('fetches an output_ref from the blob route when opened', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const region = await conversation();
    const call = (
      await within(region).findAllByText(/^go test \.\/internal\/gate\/\.\.\.$/)
    )[0] as HTMLElement;
    await user.click(call);
    expect(
      await within(call.closest('details') as HTMLElement).findByLabelText('Output'),
    ).toHaveTextContent('PASS: TestRenderGateComment');
  });

  it('shows a spinner for a running tool', async () => {
    await open('/threads/TH-6');
    const region = await conversation();
    const call = (await within(region).findAllByText(/gh pr create/))[0] as HTMLElement;
    expect(within(call.closest('details') as HTMLElement).getByRole('status')).toBeVisible();
  });
});

describe('file cards', () => {
  it('shows the path and the counts and opens the diff lazily', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const region = await conversation();
    const paths = await within(region).findAllByText('internal/gate/comment.go');
    // The Edit tool card shows the path too; the file card is the one with the counts.
    const path = paths.find((p) => within(p.closest('details') as HTMLElement).queryByText('+48'));
    if (!path) throw new Error('no file card');
    const card = path.closest('details') as HTMLElement;
    expect(within(card).getByText('+48')).toBeVisible();
    expect(within(card).getByText('−6')).toBeVisible();
    expect(within(card).queryByRole('region')).toBeNull();
    await user.click(path);
    expect(
      await within(card).findByRole('region', { name: 'Changes in internal/gate/comment.go' }),
    ).toBeVisible();
  });

  it('fetches a diff_ref before showing the diff', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const region = await conversation();
    const path = await within(region).findByText('internal/gate/comment_test.go');
    await user.click(path);
    expect(
      await within(path.closest('details') as HTMLElement).findByRole('region', {
        name: 'Changes in internal/gate/comment_test.go',
      }),
    ).toBeVisible();
  });
});

describe('the plan', () => {
  it('is a collapsed one-line bar that opens to the items with their statuses', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const bar = await screen.findByRole('button', { name: /Plan/ });
    expect(bar).toHaveTextContent('Plan · 2 of 4 done');
    expect(bar).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Sort by distance from the diff and cap the rows')).toBeNull();
    await user.click(bar);
    expect(bar).toHaveAttribute('aria-expanded', 'true');
    const plan = await screen.findByRole('region', { name: 'Plan' });
    expect(within(plan).getByText('Sort by distance from the diff and cap the rows')).toBeVisible();
    expect(within(plan).getByText('In progress')).toBeInTheDocument();
  });

  it('does not stick over the messages', async () => {
    await open('/threads/TH-1');
    const bar = await screen.findByRole('button', { name: /Plan/ });
    expect(bar.closest('section')?.className).not.toMatch(/sticky/);
  });
});

describe('approvals', () => {
  it('lets the owner allow once and shows who decided', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-6', { user: TOM });
    const card = (await screen.findAllByRole('group', { name: 'Allow Bash?' })).at(
      -1,
    ) as HTMLElement;
    await user.click(within(card).getByRole('button', { name: 'Allow once' }));
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)).toMatchObject({
        path: '/api/v1/threads/TH-6/approvals/ap-2:resolve',
        body: { decision: 'allow_once' },
      });
    });
  });

  it('asks for a message when denying', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-6', { user: TOM });
    const card = (await screen.findAllByRole('group', { name: 'Allow Bash?' })).at(
      -1,
    ) as HTMLElement;
    await user.click(within(card).getByRole('button', { name: 'Deny…' }));
    await user.type(within(card).getByLabelText('Message for the agent'), 'Not yet');
    await user.click(within(card).getByRole('button', { name: 'Deny' }));
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)?.body).toEqual({ decision: 'deny', message: 'Not yet' });
    });
  });

  it('is read-only for a viewer', async () => {
    await open('/threads/TH-6', { user: INES });
    const card = (await screen.findAllByRole('group', { name: 'Allow Bash?' })).at(
      -1,
    ) as HTMLElement;
    expect(within(card).queryByRole('button')).toBeNull();
    expect(within(card).getByText(/Waiting for the owner or a collaborator/)).toBeVisible();
  });

  it('is read-only for a nonmember, and for a nonmember administrator', async () => {
    const rec = mockThreads.threads.get('TH-6');
    if (!rec) throw new Error('fixture');
    const admin = MOCK_USERS[0]?.user.id;
    rec.thread.members = rec.thread.members.filter((m) => m.user_id !== admin);
    expect(rec.thread.owner_id).not.toBe(admin);
    for (const user of [INES, 0]) {
      await open('/threads/TH-6', { user });
      const card = (await screen.findAllByRole('group', { name: 'Allow Bash?' })).at(
        -1,
      ) as HTMLElement;
      expect(within(card).queryByRole('button')).toBeNull();
      expect(within(card).getByText(/Waiting for the owner or a collaborator/)).toBeVisible();
      cleanup();
    }
  });

  it('shows a resolved request with the decision and the person', async () => {
    await open('/threads/TH-6', { user: TOM });
    const resolved = await screen.findByText(/Allowed once by/);
    expect(resolved).toBeVisible();
    await waitFor(() => {
      expect(resolved).toHaveTextContent('Allowed once by Tom');
    });
  });
});

describe('system cards', () => {
  it('shows no blocked-request card, and no web line for a former egress.denied', async () => {
    await open('/threads/TH-1', { user: TOM });
    await screen.findByRole('group', { name: 'Pull request acme-app#412' });
    expect(screen.queryByText(/Blocked request to/)).toBeNull();
    expect(screen.queryByRole('group', { name: /Blocked request to/ })).toBeNull();
    expect(screen.queryByText(/^Web:/)).toBeNull();
    expect(screen.queryByText(/allowed sites/)).toBeNull();
  });

  it('shows no blocked-request card on the approvals thread', async () => {
    await open('/threads/TH-6', { user: TOM });
    await screen.findAllByRole('group', { name: 'Allow Bash?' });
    expect(screen.queryByText(/Blocked request to/)).toBeNull();
  });

  it('shows the pull request card with a safe link', async () => {
    await open('/threads/TH-1');
    const card = await screen.findByRole('group', { name: 'Pull request acme-app#412' });
    const link = within(card).getByRole('link', { name: 'acme-app#412' });
    expect(link).toHaveAttribute('href', 'https://github.example/acme/acme-app/pull/412');
    expect(link).toHaveAttribute('rel', expect.stringContaining('noopener'));
    expect(link).toHaveAttribute('target', '_blank');
    expect(within(card).getByText('Open')).toBeVisible();
  });

  it('draws the preview card from the previews route, once, after the pull request card', async () => {
    await open('/threads/TH-1');
    const pr = await screen.findByRole('group', { name: 'Pull request acme-app#412' });
    const card = await screen.findByRole('group', { name: 'Preview on port 3000' });
    expect(within(card).getByText(/vite/)).toBeVisible();
    expect(screen.getAllByRole('group', { name: /^Preview on port/ })).toHaveLength(1);
    expect(pr.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it('shows no preview card for a thread that serves nothing', async () => {
    await open('/threads/TH-2');
    await screen.findByLabelText('Message Codex');
    expect(screen.queryByRole('group', { name: /^Preview on port/ })).toBeNull();
  });

  it('refetches the previews when the thread changes', async () => {
    await open('/threads/TH-2');
    startRealtime();
    await screen.findByLabelText('Message Codex');
    const rec = mockThreads.threads.get('TH-2');
    if (!rec) throw new Error('fixture');
    mockThreads.previews.set('TH-2', [
      {
        port: 8080,
        process: null,
        url: 'https://preview.example/th-2/8080',
        first_seen_at: new Date().toISOString(),
        last_seen_at: new Date().toISOString(),
      },
    ]);
    rec.thread.version += 1;
    act(() => {
      commitChange(['entity:TH-2', 'collection:threads'], {
        ref: 'TH-2',
        event_type: 'threads.thread.updated',
        op: 'updated',
      });
    });
    expect(await screen.findByRole('group', { name: 'Preview on port 8080' })).toBeVisible();
  });
});

describe('preview discovery', () => {
  it('draws a new preview card on console.preview.opened, with the thread version unchanged', async () => {
    startRealtime();
    await open('/threads/TH-2');
    await screen.findByLabelText('Message Codex');
    mockThreads.previews.set('TH-2', [
      {
        port: 5173,
        process: null,
        url: 'https://preview.example/th-2/5173',
        first_seen_at: new Date().toISOString(),
        last_seen_at: new Date().toISOString(),
      },
    ]);
    act(() => {
      commitChange(['entity:TH-2'], {
        ref: 'TH-2',
        event_type: 'console.preview.opened',
        op: 'created',
      });
    });
    expect(await screen.findByRole('group', { name: 'Preview on port 5173' })).toBeVisible();
  });
});

describe('failed, provisioning and queued threads', () => {
  it('shows the repo access error with Retry and the admin link', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-7');
    const alert = await screen.findByRole('alert');
    await within(alert).findByText('The Wrapt GitHub App cannot access acme-crm.');
    expect(within(alert).getByText('The Wrapt GitHub App cannot access acme-crm.')).toBeVisible();
    expect(within(alert).getByRole('link', { name: 'Admin, Integrations' })).toHaveAttribute(
      'href',
      '/admin/integrations',
    );
    await user.click(within(alert).getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(mockThreads.writes.at(-1)?.path).toContain('TH-7:retry');
    });
  });

  it('lists the machine steps with their states once the provisioning block is opened', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-8');
    await user.click(await screen.findByRole('button', { name: /Provisioning thread/ }));
    const list = await screen.findByRole('list', { name: 'Starting the machine' });
    const steps = within(list).getAllByRole('listitem');
    expect(steps.length).toBeGreaterThan(3);
    expect(steps.map((s) => s.dataset['state'])).toContain('running');
    expect(steps.map((s) => s.dataset['state'])).toContain('pending');
  });

  it('keeps the machine steps collapsed on running, idle and done threads', async () => {
    await open('/threads/TH-1');
    await conversation();
    await screen.findByText(/Renderer done and tested/);
    expect(screen.queryByRole('list', { name: 'Starting the machine' })).toBeNull();
  });

  it('shows the queue position and time for a queued thread', async () => {
    await open('/threads/TH-9');
    expect(await screen.findByText(/Queued: position 1/)).toBeVisible();
  });

  describe('why a queued thread waits', () => {
    it('says when capacity resumes, in local time, when the thread has a resume time', async () => {
      const resumes = new Date(2026, 9, 26, 14, 5).toISOString();
      const rec = mockThreads.threads.get('TH-9');
      if (!rec) throw new Error('no TH-9');
      rec.thread.capacity_resumes_at = resumes;
      await open('/threads/TH-9');
      expect(await screen.findByText('Waiting for capacity; resumes at 14:05')).toBeVisible();
    });
  });
});

describe('scrolling', () => {
  const setGeometry = (el: HTMLElement, top: number, height: number, client: number) => {
    Object.defineProperty(el, 'scrollHeight', { configurable: true, value: height });
    Object.defineProperty(el, 'clientHeight', { configurable: true, value: client });
    el.scrollTop = top;
  };

  it('shows "New messages" when the reader scrolled up, and hides it on click', async () => {
    startRealtime();
    const user = userEvent.setup();
    await open('/threads/TH-2');
    const scroller = await screen.findByTestId('conversation-scroll');
    setGeometry(scroller, 0, 2000, 400);
    act(() => {
      scroller.dispatchEvent(new Event('scroll', { bubbles: true }));
    });
    await user.type(await screen.findByLabelText(/Message Codex/), 'Yes, write it up.{Enter}');
    const pill = await screen.findByRole('button', { name: 'New messages' });
    await user.click(pill);
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'New messages' })).toBeNull();
    });
  });
});
