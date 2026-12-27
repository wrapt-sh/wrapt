import { formatRef, parseTextRef } from '@wrapt/api-client/refs';
import { RichTextEditor, type EditorHostServices } from '@wrapt/editor';
import { normalizeMarkdown } from '@wrapt/editor/markdown';
import { cleanup, configure, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { createElement, Suspense } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { extractHandles, mockComments, resetMockComments } from '@/mocks/comments';

configure({ asyncUtilTimeout: 5000 });

const fixtures = import.meta.glob<string>(
  '../../../../../packages/editor/fixtures/markdown/*/canonical.md',
  { query: '?raw', import: 'default', eager: true },
);
resetMockComments();
const mockBodies = [...mockComments.items.values()].flatMap((rows) =>
  [...rows.values()].map((comment) => ({
    name: `mock comment ${comment.id}`,
    body: comment.body_md,
  })),
);
const cases = [
  ...Object.entries(fixtures).map(([path, body]) => ({
    name: path.split('/').at(-2) ?? path,
    body,
  })),
  ...mockBodies,
  {
    name: 'agent heading and table',
    body: '# Agent summary\n\n| Sample | Owner |\n| --- | --- |\n| [[T-1]] | @maya |\n',
  },
  { name: 'old literal trailing mention', body: 'A literal \\@maya' },
];
const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => ref,
  openRef: () => undefined,
};

/** Scan valid text references using the API's grammar, excluding escaped text and code runs. */
function refs(body: string): string[] {
  const found: string[] = [];
  const tokens = /(`+)[\s\S]*?\1|\\[\s\S]|\[\[[^\n]*?\]\]/g;
  for (const match of body.matchAll(tokens)) {
    if (!match[0].startsWith('[[')) continue;
    const parsed = parseTextRef(match[0]);
    if (parsed.ok) found.push(formatRef(parsed.value.ref));
  }
  return [...new Set(found)].sort();
}
afterEach(cleanup);

describe('comment editor Markdown round-trips (G6, D19)', () => {
  it('covers every golden fixture and the seeded mock comment bodies', () => {
    expect(Object.keys(fixtures).length).toBeGreaterThan(0);
    expect(cases.length).toBe(Object.keys(fixtures).length + mockBodies.length + 2);
  });
  it.each(cases)(
    '$name loads and submits unchanged without changing mentions or references',
    async ({ body }) => {
      const onSubmit = vi.fn<(markdown: string) => void>();
      const onContentError = vi.fn();
      render(
        createElement(
          Suspense,
          { fallback: null },
          createElement(RichTextEditor, {
            preset: 'comment',
            value: body,
            services,
            onSubmit,
            onContentError,
          }),
        ),
      );
      const box = await screen.findByRole('textbox', { name: 'Comment' });
      await waitFor(() => expect(box).toHaveAttribute('contenteditable', 'true'));
      expect(onContentError).not.toHaveBeenCalled();
      box.focus();
      // A document containing only a child-page chip starts with that chip selected: Mod-Enter
      // deliberately opens it. Select the document first to exercise the submit shortcut instead.
      fireEvent.keyDown(box, { key: 'a', code: 'KeyA', ctrlKey: true });
      fireEvent.keyDown(box, { key: 'Enter', code: 'Enter', ctrlKey: true });
      const submitted = onSubmit.mock.calls[0]?.[0];
      expect(submitted).toBe(normalizeMarkdown(body));
      expect(onSubmit).toHaveBeenCalledOnce();
      expect(extractHandles(submitted ?? '')).toEqual(extractHandles(body));
      expect(refs(submitted ?? '')).toEqual(refs(body));
      if (body.startsWith('# Agent')) {
        expect(box.querySelector('h1')).not.toBeNull();
        expect(box.querySelector('table')).not.toBeNull();
        expect(submitted).toContain('| [[T-1]] | @maya |');
      }
    },
  );
});
