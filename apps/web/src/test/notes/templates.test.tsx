import type { NoteActions, NoteEditorHandle, RichTextEditorProps } from '@wrapt/editor';
import { act, configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createElement } from 'react';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getCollabServer } from '@/mocks/collab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes, seedMirrorNotes } from '@/mocks/notes';
import { installFastTimers, type FastTimers } from './clock';
import { open, setupNotesWorld } from './harness';

/*
 * The "Get started with" starter and the editor actions (UI5 B4, B5). The page body is the real
 * editor; the mock wraps its host props to spy on the handle and to reach the note actions the
 * selection toolbar and the slash menu call (their own tests live in the editor package).
 */
const seen = vi.hoisted(() => ({
  handle: undefined as unknown as { current: NoteEditorHandle | undefined },
  actions: undefined as unknown as { current: NoteActions | undefined },
  apply: undefined as unknown as { current: ((blocks: unknown) => boolean) | undefined },
}));
seen.handle = { current: undefined };
seen.actions = { current: undefined };
seen.apply = { current: undefined };

vi.mock('@wrapt/editor', async (importOriginal) => {
  const original = await importOriginal<typeof import('@wrapt/editor')>();
  return {
    ...original,
    RichTextEditor: (props: RichTextEditorProps) => {
      if (props.preset === 'comment') {
        return createElement('textarea', {
          'aria-label': props.ariaLabel,
          defaultValue: props.value,
          autoFocus: props.autoFocus,
          onChange: (event: { target: { value: string } }) => props.onChange?.(event.target.value),
        });
      }
      seen.actions.current = props.noteActions;
      return createElement(original.RichTextEditor, {
        ...props,
        onReady: (handle: NoteEditorHandle) => {
          const wrapped: NoteEditorHandle = {
            isEmpty: () => handle.isEmpty(),
            focus: () => {
              handle.focus();
            },
            applyTemplate: (blocks) => {
              const result = seen.apply.current ? seen.apply.current(blocks) : undefined;
              return result ?? handle.applyTemplate(blocks);
            },
          };
          seen.handle.current = wrapped;
          props.onReady?.(wrapped);
        },
      });
    },
  };
});

setupNotesWorld();
beforeAll(() => {
  configure({ asyncUtilTimeout: 40_000 });
  vi.setConfig({ testTimeout: 30_000 });
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});
let clock: FastTimers;
afterEach(() => {
  clock.restore();
});
beforeEach(() => {
  clock = installFastTimers();
  seen.handle.current = undefined;
  seen.actions.current = undefined;
  seen.apply.current = undefined;
  seedMirrorNotes();
});

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const NAMES = ['Spec', 'Design doc', 'Meeting agenda', 'Decision record'];

describe('the template starter (UI5 B4)', () => {
  it('shows "Get started with", four chips and the all-templates menu on an empty writable page', async () => {
    const user = userEvent.setup();
    await open('/notes/N-15');
    const starter = await screen.findByRole('group', { name: 'Page templates' });
    expect(within(starter).getByText('Get started with')).toBeVisible();
    for (const name of NAMES) {
      expect(within(starter).getByRole('button', { name })).toBeVisible();
    }
    await user.click(within(starter).getByRole('button', { name: 'All templates' }));
    const items = await screen.findAllByRole('menuitem');
    expect(items.map((item) => item.textContent)).toEqual([
      'Spec',
      'Design doc',
      'Meeting agenda',
      'Decision record',
      'Experiment readout',
      'Customer pilot plan',
      'Postmortem',
    ]);
    expect(items).toHaveLength(7);
  });

  it('shows nothing on a page that has content', async () => {
    await open('/notes/N-14');
    await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(seen.handle.current).toBeDefined();
    });
    expect(screen.queryByText('Get started with')).toBeNull();
  });

  it('shows nothing to a viewer', async () => {
    const id = mockNotes.notes.get('N-15')?.id ?? '';
    getCollabServer().setRole(id, MAYA, 'viewer');
    await open('/notes/N-15');
    await screen.findByText('You can view this page');
    expect(screen.queryByText('Get started with')).toBeNull();
  });

  it('applies the template and names an Untitled page after it', async () => {
    const user = userEvent.setup();
    const calls: unknown[] = [];
    seen.apply.current = (blocks) => {
      calls.push(blocks);
      return undefined as unknown as boolean;
    };
    await open('/notes/N-15');
    const starter = await screen.findByRole('group', { name: 'Page templates' });
    await user.click(within(starter).getByRole('button', { name: 'Spec' }));
    // The module's own test (templates.test.ts) checks each template's blocks; here the Spec
    // blocks reach the editor (a test outside the module may not import its internals).
    expect(calls).toHaveLength(1);
    expect((calls[0] as readonly unknown[]).slice(0, 2)).toEqual([
      { type: 'h2', text: 'Problem' },
      { type: 'p' },
    ]);
    await waitFor(() => {
      expect(mockNotes.notes.get('N-15')?.title).toBe('Spec');
    });
    await waitFor(() => {
      expect(screen.queryByText('Get started with')).toBeNull();
    });
  });

  it('keeps another title, and does not rename when the editor refuses', async () => {
    const user = userEvent.setup();
    const note = mockNotes.notes.get('N-15');
    if (!note) throw new Error('no fixture');
    seen.apply.current = () => false;
    await open('/notes/N-15');
    const starter = await screen.findByRole('group', { name: 'Page templates' });
    await user.click(within(starter).getByRole('button', { name: 'Spec' }));
    expect(note.title).toBe('Untitled');
    expect(screen.getByRole('group', { name: 'Page templates' })).toBeVisible();
  });

  it('leaves a titled page alone', async () => {
    const user = userEvent.setup();
    const note = mockNotes.notes.get('N-15');
    if (!note) throw new Error('no fixture');
    note.title = 'Roadmap notes';
    await open('/notes/N-15');
    const starter = await screen.findByRole('group', { name: 'Page templates' });
    await user.click(within(starter).getByRole('button', { name: 'All templates' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Postmortem' }));
    await waitFor(() => {
      expect(screen.queryByText('Get started with')).toBeNull();
    });
    expect(note.title).toBe('Roadmap notes');
  });
});

describe('the editor actions (UI5 B5)', () => {
  const actions = async (): Promise<NoteActions> => {
    await waitFor(() => {
      expect(seen.actions.current).toBeDefined();
    });
    return seen.actions.current as NoteActions;
  };

  it('Comment opens the page composer with the quote', async () => {
    await open('/notes/N-4');
    const noteActions = await actions();
    act(() => {
      noteActions.comment?.('Pin the base image');
    });
    const region = await screen.findByRole('region', { name: 'Page comments' });
    const box = await within(region).findByRole('textbox', { name: 'Comment' });
    expect(box).toHaveValue('> Pin the base image\n\n');
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
  });

  it('Turn into task opens New task with the title and the page link', async () => {
    const { router } = await open('/notes/N-4');
    const noteActions = await actions();
    act(() => {
      noteActions.turnIntoTask?.('Rotate the shared account');
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks');
    });
    expect(router.state.location.search).toMatchObject({
      new: 1,
      title: 'Rotate the shared account',
      from: 'N-4',
    });
  });

  it('cuts a long selection to 200 characters', async () => {
    const { router } = await open('/notes/N-4');
    const noteActions = await actions();
    act(() => {
      noteActions.turnIntoTask?.('x'.repeat(300));
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks');
    });
    expect((router.state.location.search as unknown as { title: string }).title).toHaveLength(200);
  });

  it('Page creates a child page under this page and returns its key', async () => {
    const { router } = await open('/notes/N-4');
    const noteActions = await actions();
    let page: { key: string; title: string } | null = null;
    await act(async () => {
      page = (await noteActions.createChildPage?.()) ?? null;
    });
    expect(page).not.toBeNull();
    const created = mockNotes.notes.get((page as unknown as { key: string }).key);
    expect(created?.parent).toBe('N-4');
    // The author stays on the page that holds the link.
    expect(router.state.location.pathname).toBe('/notes/N-4');
  });
});
