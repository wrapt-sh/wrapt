import { configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createElement } from 'react';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { resetMockComments, seedMockComments } from '@/mocks/comments';
import { open, setupNotesWorld } from './harness';

/*
 * Page comments (UI5 B3, D11): under the title, only when the page has comments or the composer
 * is open. The comment editor is a textarea here (jsdom cannot type into ProseMirror); the page
 * body keeps the real editor.
 */
vi.mock('@wrapt/editor', async (importOriginal) => {
  const original = await importOriginal<typeof import('@wrapt/editor')>();
  return {
    ...original,
    RichTextEditor: (props: import('@wrapt/editor').RichTextEditorProps) =>
      props.preset === 'comment'
        ? createElement('textarea', {
            'aria-label': props.ariaLabel,
            defaultValue: props.value,
            autoFocus: props.autoFocus,
            placeholder: props.placeholder,
            onKeyDown: (event: { key: string }) => {
              if (event.key === 'Escape') props.onEscape?.();
            },
            onChange: (event: { target: { value: string } }) =>
              props.onChange?.(event.target.value),
          })
        : createElement(original.RichTextEditor, props),
  };
});

setupNotesWorld();
beforeAll(() => {
  configure({ asyncUtilTimeout: 5000 });
  vi.setConfig({ testTimeout: 15_000 });
});
beforeEach(() => {
  resetMockComments();
  localStorage.clear();
});

describe('page comments (UI5 B3)', () => {
  it('shows no comments section on a page without comments', async () => {
    await open('/notes/N-4');
    await screen.findByRole('textbox', { name: 'Page title' });
    expect(screen.queryByRole('region', { name: 'Page comments' })).toBeNull();
    expect(screen.queryByRole('heading', { name: 'Comments' })).toBeNull();
  });

  it('opens the composer under the title with Add comment, focused', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Add comment' }));
    const region = await screen.findByRole('region', { name: 'Page comments' });
    const box = await within(region).findByRole('textbox', { name: 'Comment' });
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
  });

  it('posts a comment and shows it with the author and the time', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Add comment' }));
    const region = await screen.findByRole('region', { name: 'Page comments' });
    await user.type(await within(region).findByRole('textbox', { name: 'Comment' }), 'Looks right');
    await user.click(within(region).getByRole('button', { name: 'Comment' }));
    await waitFor(() => {
      expect(within(region).getByText('Looks right')).toBeVisible();
      expect(within(region).getByText('Maya Lind')).toBeVisible();
      expect(within(region).getByText(/ago|now|this minute/)).toBeVisible();
    });
  });

  it('lists existing comments without the "Comments" heading', async () => {
    seedMockComments('N-4', 2);
    await open('/notes/N-4');
    const region = await screen.findByRole('region', { name: 'Page comments' });
    await waitFor(() => {
      expect(within(region).getByText('Task comment 1')).toBeVisible();
    });
    expect(within(region).queryByRole('heading', { name: 'Comments' })).toBeNull();
  });

  it('the page composer has the mockup placeholder, no Cancel, and Escape closes it', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Add comment' }));
    const region = await screen.findByRole('region', { name: 'Page comments' });
    const box = await within(region).findByRole('textbox', { name: 'Comment' });
    expect(box).toHaveAttribute('placeholder', 'Add a comment…');
    expect(within(region).queryByRole('button', { name: 'Cancel' })).toBeNull();
    await user.type(box, '{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Page comments' })).toBeNull();
    });
  });

  it('blurring an empty page composer closes it', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await user.click(await screen.findByRole('button', { name: 'Add comment' }));
    const region = await screen.findByRole('region', { name: 'Page comments' });
    await within(region).findByRole('textbox', { name: 'Comment' });
    await user.click(await screen.findByRole('textbox', { name: 'Page title' }));
    await waitFor(() => {
      expect(screen.queryByRole('region', { name: 'Page comments' })).toBeNull();
    });
  });
});
