import { editorProbe, mountComments, setupCommentTests } from './test-helpers';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { CommentBox } from './CommentBox';

setupCommentTests();

describe('comment editor host services @SHL-FR-32', () => {
  it('passes the shell directory search to the editor instead of the textarea autocomplete', async () => {
    await mountComments(<CommentBox subject="T-1" rows={[]} />);
    expect(editorProbe).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: /^Comment/ }));
    await screen.findByRole('textbox', { name: 'Comment' });
    const props = editorProbe.mock.lastCall?.[0];
    expect(props).toMatchObject({ preset: 'comment', autoFocus: true });
    const people = await props?.services.searchPeople('ma', new AbortController().signal);
    expect(people).toContainEqual(expect.objectContaining({ handle: '@maya', name: 'Maya Lind' }));
  });

  it('passes shell ref search and entity chips to the editor', async () => {
    const search = vi.fn().mockResolvedValue({
      groups: [
        {
          items: [
            {
              ref: 'T-1',
              title: 'Example task',
              kind: 'task',
            },
          ],
        },
      ],
    });
    await mountComments(<CommentBox subject="T-1" rows={[]} />, {
      services: { search: { search } },
    });
    await userEvent.click(screen.getByRole('button', { name: /^Comment/ }));
    await screen.findByRole('textbox', { name: 'Comment' });
    const services = editorProbe.mock.lastCall?.[0].services;
    const signal = new AbortController().signal;
    expect(await services?.searchRefs('task', signal)).toEqual([
      { ref: 'T-1', title: 'Example task', kind: 'task' },
    ]);
    expect(search).toHaveBeenCalledWith('task', { limit: 8, signal });
    expect(services?.renderChip('T-1')).toBeDefined();
  });
});
