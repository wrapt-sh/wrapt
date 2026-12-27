import { screen, waitFor } from '@testing-library/react';
import type { RichTextEditorProps } from '@wrapt/editor';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { handlers, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

vi.mock('@wrapt/editor', () => ({
  RichTextEditor: (props: RichTextEditorProps) => (
    <textarea
      aria-label={props.ariaLabel}
      value={props.value}
      onChange={(event) => {
        props.onChange?.(event.target.value);
      }}
    />
  ),
}));

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

describe('New task prefill from a note (UI5 D8)', { timeout: 15_000 }, () => {
  it('prefills the title and links the page in the description', async () => {
    await openTasks('/tasks?new=1&title=Rotate%20the%20shared%20account&from=N-4', client);
    const title = await screen.findByRole('textbox', { name: 'Title' });
    expect(title).toHaveValue('Rotate the shared account');
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Description' })).toHaveValue('From [[N-4]]');
    });
  });

  it('opens the New task window from an Inbox or Home Create task link (F3-1)', async () => {
    const href = '/tasks?new=1&from=FF-3&title=Remove%20the%20stale%20flag';
    await openTasks(href, client);
    expect(await screen.findByRole('dialog', { name: 'New task' })).toBeVisible();
    expect(await screen.findByRole('textbox', { name: 'Title' })).toHaveValue(
      'Remove the stale flag',
    );
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Description' })).toHaveValue('From [[FF-3]]');
    });
  });

  it('ignores a malformed from and keeps the title', async () => {
    await openTasks('/tasks?new=1&title=Only%20a%20title&from=T-1%5D%5D', client);
    expect(await screen.findByRole('textbox', { name: 'Title' })).toHaveValue('Only a title');
    const description = screen.getByRole<HTMLTextAreaElement>('textbox', { name: 'Description' });
    expect(description.value).not.toContain('From');
  });
});
