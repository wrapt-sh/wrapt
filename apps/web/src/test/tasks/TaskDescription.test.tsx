import type { RichTextEditorProps } from '@wrapt/editor';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { handlers, mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';
import { runAxe } from '@/test/axe';

vi.mock('@wrapt/editor', async (importOriginal) => ({
  isInsideEditorSurface: (await importOriginal<typeof import('@wrapt/editor')>())
    .isInsideEditorSurface,
  RichTextEditor: (props: RichTextEditorProps) => (
    <textarea
      data-wrapt-editor-surface={props.surfaceId ?? ''}
      aria-label={props.ariaLabel}
      data-preset={props.preset}
      data-chrome={props.chrome}
      // eslint-disable-next-line jsx-a11y/no-autofocus -- Mirrors the real editor's autoFocus.
      autoFocus={props.autoFocus}
      readOnly={props.readOnly}
      value={props.value}
      onChange={(e) => props.onChange?.(e.target.value)}
      onKeyDown={(e) => {
        if (e.metaKey && e.key === 'Enter') {
          e.preventDefault();
          props.onSubmit?.(e.currentTarget.value);
        } else if (e.key === 'Escape') props.onEscape?.();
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
  const task = mockTasks.items.get('T-1');
  if (task) task.description_md = 'first\nsecond\n';
  mockTasks.descriptions.set('T-1', new Map([[1, 'first\nsecond\n']]));
});
async function edit(draft = 'my first\nsecond\n') {
  const user = userEvent.setup();
  await openTasks('/tasks/T-1', client);
  await user.click(await screen.findByRole('button', { name: 'Edit description' }));
  const input = await screen.findByRole('textbox', { name: 'Description' });
  fireEvent.change(input, { target: { value: draft } });
  return { user, input };
}
function remote(markdown: string, revision = 2) {
  const task = mockTasks.items.get('T-1');
  if (task)
    Object.assign(task, {
      description_md: markdown,
      description_rev: revision,
      version: task.version + 1,
    });
  mockTasks.descriptions.get('T-1')?.set(revision, markdown);
}

async function readView() {
  await screen.findByRole('button', { name: 'Edit description' });
  return screen.getByRole('region', { name: 'Description' });
}

describe('Task description concurrency (C3, D12, D25)', { timeout: 15_000 }, () => {
  it('renders Markdown, refs and noninteractive mentions in the read view', async () => {
    const task = mockTasks.items.get('T-1');
    if (task) task.description_md = '**Important** [[T-2|Follow-up]] @maya';
    await openTasks('/tasks/T-1', client);
    await readView();
    const read = screen.getByRole('region', { name: 'Description' });
    expect(read.querySelector('strong')).toHaveTextContent('Important');
    expect(within(read).getByRole('link', { name: 'T-2 Follow-up' })).toHaveAttribute(
      'href',
      '/r/T-2',
    );
    expect(within(read).getByText('@maya').closest('a,button,input')).toBeNull();
    expect(await runAxe(screen.getByRole('region', { name: 'Task T-1' }))).toEqual([]);
  });

  it('mounts the floating description preset on focus, saves when focus leaves and shows the server revision', async () => {
    await openTasks('/tasks/T-1', client);
    fireEvent.focus(await screen.findByRole('button', { name: 'Edit description' }));
    const input = await screen.findByRole('textbox', { name: 'Description' });
    expect(input).toHaveAttribute('data-preset', 'description');
    expect(input).toHaveAttribute('data-chrome', 'floating');
    fireEvent.change(input, { target: { value: 'Saved text' } });
    await userEvent.setup().click(document.body);
    expect(await readView()).toHaveTextContent('Saved text');
    expect(mockTasks.writes[0]?.body).toEqual({ base_rev: 1, markdown: 'Saved text' });
    expect(mockTasks.writes[0]?.ifMatch).toBeNull();
    expect(mockTasks.items.get('T-1')?.description_rev).toBe(2);
  });

  it('saves when focus moves into another editor, such as the comment composer', async () => {
    const { input } = await edit('Typed before the composer');
    const composer = document.createElement('textarea');
    composer.setAttribute('data-wrapt-editor-surface', '');
    document.body.append(composer);
    fireEvent.blur(input, { relatedTarget: composer });
    expect(await readView()).toHaveTextContent('Typed before the composer');
    expect(mockTasks.writes[0]?.body).toEqual({
      base_rev: 1,
      markdown: 'Typed before the composer',
    });
    composer.remove();
  });

  it("keeps editing when focus moves into this editor's own surface", async () => {
    const { input } = await edit('Still typing');
    const own = document.createElement('div');
    own.setAttribute(
      'data-wrapt-editor-surface',
      input.getAttribute('data-wrapt-editor-surface') ?? '',
    );
    expect(own.getAttribute('data-wrapt-editor-surface')).not.toBe('');
    document.body.append(own);
    fireEvent.blur(input, { relatedTarget: own });
    await act(async () => {
      await Promise.resolve();
    });
    expect(mockTasks.writes).toHaveLength(0);
    expect(screen.getByRole('textbox', { name: 'Description' })).toBeInTheDocument();
    own.remove();
  });

  it('submits with Mod-Enter and cancels with Esc without writing', async () => {
    const { user, input } = await edit();
    await user.click(input);
    await user.keyboard('{Escape}');
    expect(await readView()).toHaveTextContent('first');
    expect(mockTasks.writes).toHaveLength(0);
    await user.click(screen.getByRole('button', { name: 'Edit description' }));
    const again = await screen.findByRole('textbox', { name: 'Description' });
    fireEvent.change(again, { target: { value: 'Submitted with a chord' } });
    await user.click(again);
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    expect(await readView()).toHaveTextContent('Submitted with a chord');
  });

  it('shows the clean three-way merged server text, then uses the new description_rev', async () => {
    const { user } = await edit();
    remote('first\ntheir second\n');
    await user.click(document.body);
    expect(await readView()).toHaveTextContent('my first their second');
    await user.click(screen.getByRole('button', { name: 'Edit description' }));
    fireEvent.change(await screen.findByRole('textbox', { name: 'Description' }), {
      target: { value: 'next' },
    });
    await user.click(document.body);
    await waitFor(() => {
      expect(mockTasks.writes[1]?.body).toEqual({ base_rev: 3, markdown: 'next' });
    });
  });

  it('saves after an unrelated property change without If-Match or a conflict', async () => {
    const { user } = await edit();
    Object.assign(mockTasks.items.get('T-1') ?? {}, { priority: 'high', version: 2 });
    await user.click(document.body);
    expect(await readView()).toHaveTextContent('my first');
    expect(mockTasks.items.get('T-1')?.priority).toBe('high');
    expect(mockTasks.writes[0]?.ifMatch).toBeNull();
    expect(screen.queryByRole('region', { name: 'Description conflict' })).toBeNull();
  });

  it.each(['Keep mine', 'Take theirs'])('resolves overlapping edits with %s', async (choice) => {
    const { user } = await edit();
    remote('their first\nsecond\n');
    await user.click(document.body);
    const conflict = await screen.findByRole('region', { name: 'Description conflict' });
    expect(within(conflict).getByLabelText('Their description')).toHaveTextContent('their first');
    expect(within(conflict).getByLabelText('Your description')).toHaveTextContent('my first');
    await user.click(within(conflict).getByRole('button', { name: choice }));
    expect(await readView()).toHaveTextContent(choice === 'Keep mine' ? 'my first' : 'their first');
    if (choice === 'Keep mine')
      expect(mockTasks.writes[1]?.body).toEqual({ base_rev: 2, markdown: 'my first\nsecond\n' });
    else expect(mockTasks.writes).toHaveLength(1);
  });

  it('allows editing and saving merged_with_markers against the current revision', async () => {
    const { user } = await edit();
    remote('their first\nsecond\n');
    await user.click(document.body);
    const merged = await screen.findByRole('textbox', { name: 'Merged description' });
    expect((merged as HTMLTextAreaElement).value).toContain('<<<<<<< theirs');
    fireEvent.change(merged, { target: { value: 'Resolved together' } });
    await user.click(screen.getByRole('button', { name: 'Save merged description' }));
    expect(await readView()).toHaveTextContent('Resolved together');
    expect(mockTasks.writes[1]?.body).toEqual({ base_rev: 2, markdown: 'Resolved together' });
  });

  it('handles an expired base without a merged_with_markers field', async () => {
    const { user } = await edit();
    remote('their first\nsecond\n');
    mockTasks.descriptions.get('T-1')?.delete(1);
    await user.click(document.body);
    await screen.findByRole('region', { name: 'Description conflict' });
    expect(screen.queryByRole('textbox', { name: 'Merged description' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Take theirs' }));
    expect(await readView()).toHaveTextContent('their first');
  });

  it('preserves a draft and its original base_rev through an entity refetch', async () => {
    const { input, user } = await edit();
    remote('first\ntheir second\n');
    await act(() => client.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'tasks' }));
    expect(input).toHaveValue('my first\nsecond\n');
    expect(
      await screen.findByText('The description changed while you were editing.'),
    ).toBeVisible();
    await user.click(document.body);
    expect(await readView()).toHaveTextContent('my first their second');
    expect(mockTasks.writes[0]?.body).toMatchObject({ base_rev: 1 });
  });

  it('refreshes an unrelated 412, keeps the draft and asks to review before saving again', async () => {
    const { input, user } = await edit();
    remote('first\ntheir second\n');
    server.use(
      http.post(
        '/api/v1/tasks/T-1\\:editDescription',
        () =>
          HttpResponse.json(
            { code: 'version_conflict', status: 412, current: mockTasks.items.get('T-1') },
            { status: 412 },
          ),
        { once: true },
      ),
    );
    await user.click(document.body);
    expect(await screen.findByText('The task changed. Review and save again')).toBeVisible();
    expect(input).toHaveValue('my first\nsecond\n');
    expect(screen.queryByRole('region', { name: 'Description conflict' })).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Save description' }));
    expect(await readView()).toHaveTextContent('my first');
    expect(mockTasks.writes.at(-1)?.body).toMatchObject({ base_rev: 2 });
  });
});
