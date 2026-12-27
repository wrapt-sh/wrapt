import type { RichTextEditorProps } from '@wrapt/editor';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { handlers, mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

// Match the public editor contract: typing stays local for 150 ms; blur and Mod-Enter flush
// synchronously. Both callbacks can run before React commits the host's onChange state update.
vi.mock('@wrapt/editor', async () => {
  const { useCallback, useEffect, useLayoutEffect, useRef } = await import('react');
  return {
    RichTextEditor: (props: RichTextEditorProps) => {
      const input = useRef<HTMLTextAreaElement>(null);
      const latest = useRef(props);
      useLayoutEffect(() => {
        latest.current = props;
      });
      const pending = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
      const flush = useCallback(() => {
        if (pending.current === undefined) return;
        clearTimeout(pending.current);
        pending.current = undefined;
        latest.current.onChange?.(input.current?.value ?? '');
      }, []);
      useEffect(() => flush, [flush]);
      return (
        <textarea
          ref={input}
          aria-label={props.ariaLabel}
          defaultValue={props.value}
          readOnly={props.readOnly}
          onChange={() => {
            clearTimeout(pending.current);
            pending.current = setTimeout(flush, 150);
          }}
          onBlur={flush}
          onKeyDown={(event) => {
            if (event.metaKey && event.key === 'Enter') {
              event.preventDefault();
              flush();
              props.onSubmit?.(event.currentTarget.value);
            }
          }}
        />
      );
    },
  };
});

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  vi.useRealTimers();
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

describe('Description submission before the editor debounce (B6, C3)', { timeout: 15_000 }, () => {
  it.each(['editor Mod-Enter', 'form submit', 'Create button'])(
    '@TSK-FR-01 creates the visible description immediately through %s',
    async (submit) => {
      await openTasks('/tasks?new=1', client);
      const title = await screen.findByRole('textbox', { name: 'Title' });
      fireEvent.change(title, { target: { value: 'Immediate creation' } });
      const editor = await screen.findByRole('textbox', { name: 'Description' });
      editor.focus();
      vi.useFakeTimers();
      act(() => {
        fireEvent.change(editor, { target: { value: 'A short description\n' } });
        if (submit === 'editor Mod-Enter')
          fireEvent.keyDown(editor, { key: 'Enter', metaKey: true });
        else if (submit === 'form submit') {
          const form = title.closest('form');
          if (!form) throw new Error('Missing New task form');
          // Also covers requestSubmit() from the dialog shortcut while the editor has focus.
          fireEvent.submit(form);
        } else fireEvent.click(screen.getByRole('button', { name: 'Create task' }));
      });
      await act(() => vi.advanceTimersByTimeAsync(0));
      vi.useRealTimers();
      await waitFor(() => {
        expect(mockTasks.writes).toHaveLength(1);
      });
      expect(mockTasks.writes[0]?.body).toMatchObject({
        title: 'Immediate creation',
        description_md: 'A short description\n',
      });
    },
  );

  it.each(['editor Mod-Enter', 'focus leaving the editor'])(
    '@TSK-FR-07 saves the visible description immediately through %s',
    async (submit) => {
      await openTasks('/tasks/T-1', client);
      fireEvent.click(await screen.findByRole('button', { name: 'Edit description' }));
      const editor = await screen.findByRole('textbox', { name: 'Description' });
      editor.focus();
      vi.useFakeTimers();
      act(() => {
        fireEvent.change(editor, { target: { value: 'Immediately saved description\n' } });
        if (submit === 'editor Mod-Enter')
          fireEvent.keyDown(editor, { key: 'Enter', metaKey: true });
        else editor.blur();
      });
      await act(() => vi.advanceTimersByTimeAsync(0));
      vi.useRealTimers();
      await waitFor(() => {
        expect(mockTasks.writes).toHaveLength(1);
      });
      expect(mockTasks.writes[0]?.body).toEqual({
        base_rev: 1,
        markdown: 'Immediately saved description\n',
      });
    },
  );
});
