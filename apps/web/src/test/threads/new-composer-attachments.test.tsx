import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { clearClientState } from '@/data/session';
import { mockThreads } from '@/mocks/threads';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Attach files in the new-thread composer (threads-composer TC6; mockup `composerHTML` ctx `new`):
 * the + menu holds files as chips, nothing uploads before Send, then the thread is created holding
 * its first message, the files upload against the new key and the message is released with them.
 */
const uploadFile = vi.fn();
vi.mock('@wrapt/api-client/files', () => ({
  uploadFile: (options: unknown) => uploadFile(options) as unknown,
}));

setupThreadsWorld();

const releases: { key: string; body: unknown }[] = [];
let releaseStatus = 200;
/** How many releases answer 503 before one succeeds. */
let releaseFailures = 0;

beforeEach(() => {
  initProjects({
    ...mockBootstrap,
    isolation: false,
    projects: [{ id: 'p-default', slug: 'default', name: 'Default', role: 'member', modules: [] }],
  });
  uploadFile.mockReset();
  let n = 0;
  uploadFile.mockImplementation(() => Promise.resolve({ id: `file-${String((n += 1))}` }));
  releases.length = 0;
  releaseStatus = 200;
  releaseFailures = 0;
  server.use(
    http.post('/api/v1/threads/:key/first-input', async ({ params, request }) => {
      releases.push({ key: String(params.key), body: await request.json() });
      if (releaseFailures > 0) {
        releaseFailures -= 1;
        return HttpResponse.json(
          { type: 'x', title: 'Unavailable', status: 503, code: 'unavailable' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } },
        );
      }
      if (releaseStatus === 409)
        return HttpResponse.json(
          { type: 'x', title: 'Conflict', status: 409, code: 'conflict' },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        );
      return HttpResponse.json({ seq: 1, queued: false });
    }),
  );
});
afterEach(async () => {
  server.resetHandlers();
  await clearClientState();
  resetProjects();
});

const file = (name: string) => new File([new Uint8Array(5)], name, { type: 'text/plain' });
const composer = () => screen.findByRole('textbox', { name: 'Message for a new thread' });
const send = () => screen.getByRole('button', { name: 'Send' });
const posts = () =>
  mockThreads.writes.filter((w) => w.method === 'POST' && w.path === '/api/v1/threads');
const choose = (...files: File[]) => {
  fireEvent.change(screen.getByTestId('attach-input'), { target: { files } });
};

describe('Attach files in the new-thread composer', () => {
  it('opens with Attach files first, then a separator, and holds the chosen files as chips', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await composer();
    const plus = screen.getByRole('button', { name: 'Add' });
    expect(plus).toHaveAttribute('title', expect.stringMatching(/^Attach files, link a task/));
    await user.click(plus);
    const items = await screen.findAllByRole('menuitem');
    expect(items[0]).toHaveAccessibleName('Attach files');
    expect(screen.getAllByRole('separator').length).toBeGreaterThan(0);
    choose(file('brief.txt'));
    expect(screen.getByText('brief.txt')).toBeVisible();
    expect(screen.getByText('5 B')).toBeVisible();
    expect(uploadFile).not.toHaveBeenCalled();
    expect(posts()).toHaveLength(0);
  });

  it('removes a chip', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await composer();
    choose(file('brief.txt'));
    await user.click(screen.getByRole('button', { name: 'Remove brief.txt' }));
    expect(screen.queryByText('brief.txt')).toBeNull();
  });

  it('adds dropped files', async () => {
    await open('/threads');
    const box = (await composer()).parentElement as HTMLElement;
    fireEvent.drop(box, { dataTransfer: { files: [file('dropped.txt')], types: ['Files'] } });
    expect(screen.getByText('dropped.txt')).toBeVisible();
    expect(uploadFile).not.toHaveBeenCalled();
  });

  it('creates holding the first message, uploads against the new key, releases, then navigates', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await user.type(await composer(), 'Read these');
    choose(file('a.txt'), file('b.txt'));
    await user.click(send());
    await waitFor(() => {
      expect(releases).toHaveLength(1);
    });
    expect(posts()).toHaveLength(1);
    expect(posts()[0]?.body).toMatchObject({
      message: 'Read these',
      project: 'default',
      hold_first_input: true,
    });
    const key = releases[0]?.key ?? '';
    expect(key).toMatch(/^TH-\d+$/);
    expect(uploadFile).toHaveBeenCalledTimes(2);
    expect(uploadFile).toHaveBeenCalledWith(
      expect.objectContaining({ ownerRef: key, purpose: 'attachment' }),
    );
    expect(releases[0]?.body).toEqual({ attachments: ['file-1', 'file-2'] });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/threads/${key}`);
    });
  });

  it('does not hold the message when there are no files', async () => {
    const user = userEvent.setup();
    await open('/threads');
    await user.type(await composer(), 'No files{Enter}');
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    expect(posts()[0]?.body).toEqual({ message: 'No files', project: 'default' });
    expect(releases).toHaveLength(0);
  });

  it('stays on the composer when an upload fails, then releases instead of creating again', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await user.type(await composer(), 'Two files');
    uploadFile.mockImplementationOnce(() => Promise.resolve({ id: 'file-ok' }));
    uploadFile.mockImplementationOnce(() => Promise.reject(new Error('The upload failed.')));
    choose(file('good.txt'), file('bad.txt'));
    await user.click(send());
    expect(await screen.findByText(/Some files did not upload/)).toBeVisible();
    expect(router.state.location.pathname).toBe('/threads');
    expect(releases).toHaveLength(0);
    expect(send()).toBeDisabled();
    const key = (mockThreads.writes.find((w) => w.path === '/api/v1/threads')?.body ?? {}) as {
      message?: string;
    };
    expect(key.message).toBe('Two files');
    // Retrying uploads the failed file to the created thread; the next send releases.
    uploadFile.mockImplementation(() => Promise.resolve({ id: 'file-retried' }));
    await user.click(screen.getByRole('button', { name: 'Retry bad.txt' }));
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    await user.click(send());
    await waitFor(() => {
      expect(releases).toHaveLength(1);
    });
    expect(posts()).toHaveLength(1);
    expect(releases[0]?.body).toEqual({ attachments: ['file-ok', 'file-retried'] });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/threads/${releases[0]?.key ?? ''}`);
    });
  });

  it('keeps the created thread when the release fails, and the next send releases it (review)', async () => {
    const user = userEvent.setup();
    releaseFailures = 1;
    const { router } = await open('/threads');
    await user.type(await composer(), 'Release later');
    choose(file('a.txt'));
    await user.click(send());
    await waitFor(() => {
      expect(releases).toHaveLength(1);
    });
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(router.state.location.pathname).toBe('/threads');
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    await user.click(send());
    await waitFor(() => {
      expect(releases).toHaveLength(2);
    });
    expect(posts()).toHaveLength(1);
    expect(uploadFile).toHaveBeenCalledTimes(1);
    expect(releases[1]).toEqual({ key: releases[0]?.key, body: { attachments: ['file-1'] } });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/threads/${releases[0]?.key ?? ''}`);
    });
  });

  it('uploads a file chosen after a failed upload before it releases (review)', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads');
    await user.type(await composer(), 'Swap a file');
    uploadFile.mockImplementationOnce(() => Promise.resolve({ id: 'file-ok' }));
    uploadFile.mockImplementationOnce(() => Promise.reject(new Error('The upload failed.')));
    choose(file('good.txt'), file('bad.txt'));
    await user.click(send());
    expect(await screen.findByText(/Some files did not upload/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Remove bad.txt' }));
    uploadFile.mockImplementation(() => Promise.resolve({ id: 'file-new' }));
    choose(file('new.txt'));
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    await user.click(send());
    await waitFor(() => {
      expect(releases).toHaveLength(1);
    });
    const key = releases[0]?.key ?? '';
    expect(uploadFile).toHaveBeenLastCalledWith(
      expect.objectContaining({ ownerRef: key, purpose: 'attachment' }),
    );
    expect(releases[0]?.body).toEqual({ attachments: ['file-ok', 'file-new'] });
    expect(posts()).toHaveLength(1);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/threads/${key}`);
    });
  });

  it('locks the message and settings once the thread holds them (review)', async () => {
    const user = userEvent.setup();
    await open('/threads');
    const box = await composer();
    await user.type(box, 'Held text');
    uploadFile.mockImplementationOnce(() => Promise.reject(new Error('The upload failed.')));
    choose(file('bad.txt'));
    expect(box).not.toHaveAttribute('readonly');
    expect(screen.getByTitle('Agent, model and reasoning')).toBeEnabled();
    await user.click(send());
    expect(await screen.findByText(/Some files did not upload/)).toBeVisible();
    expect(box).toHaveAttribute('readonly');
    await user.type(box, ' changed');
    expect(box).toHaveValue('Held text');
    expect(screen.getByTitle('Agent, model and reasoning')).toBeDisabled();
    expect(screen.getByTitle('Permission mode')).toBeDisabled();
    // Only *Attach files* stays in the + menu: the rest would change what was already sent.
    await user.click(screen.getByRole('button', { name: 'Add' }));
    const items = await screen.findAllByRole('menuitem');
    expect(items.map((i) => i.textContent)).toEqual(['Attach files']);
  });

  it('shows the server message of a 422 at hold_first_input and keeps the files', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/threads', () =>
        HttpResponse.json(
          {
            type: 'x',
            title: 'Invalid request',
            status: 422,
            code: 'validation_failed',
            errors: [
              {
                pointer: '/hold_first_input',
                code: 'invalid',
                message: 'This machine image cannot take files; rebuild the thread image.',
              },
            ],
          },
          { status: 422, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const { router } = await open('/threads');
    await user.type(await composer(), 'With a file');
    choose(file('brief.txt'));
    await user.click(send());
    expect(await screen.findByText(/cannot take files/)).toBeVisible();
    expect(screen.getByText('brief.txt')).toBeVisible();
    expect(router.state.location.pathname).toBe('/threads');
  });
});

describe('Attach files in the follow-up composer', () => {
  it('locks the chips while a suspended thread wakes up for the message (review)', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-10', { user: 1 });
    expect(await screen.findByText('Suspended. Sending a message resumes it.')).toBeVisible();
    choose(file('a.txt'));
    await user.type(await screen.findByLabelText('Message Claude Code'), 'Go on');
    await waitFor(() => {
      expect(send()).toBeEnabled();
    });
    expect(screen.getByRole('button', { name: 'Remove a.txt' })).toBeVisible();
    await user.click(send());
    expect(await screen.findByText(/^Resuming the thread\./)).toBeVisible();
    // The ids were taken at Send: a file removed now would still go with the message.
    expect(screen.getByText('a.txt')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Remove a.txt' })).toBeNull();
  });
});
