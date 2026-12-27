import { RichTextEditor } from '@wrapt/editor';
import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';

/*
 * List markers in real Chromium with the app's stylesheet (Tailwind preflight sets
 * `list-style: none` on `ul` and `ol`): the editor's CSS must restore them, except for task lists.
 */

const markdown = [
  '- bullet one',
  '  - nested bullet',
  '- bullet two',
  '',
  '1. first',
  '2. second',
  '',
  '- [ ] a task',
  '- [x] a done task',
].join('\n');

describe('list markers under the preflight', () => {
  it('shows disc, decimal and circle markers, and none on task lists', async () => {
    render(
      <Suspense fallback={<p>loading</p>}>
        <RichTextEditor
          preset="description"
          value={markdown}
          ariaLabel="Body"
          services={{
            searchRefs: () => Promise.resolve([]),
            searchPeople: () => Promise.resolve([]),
            renderChip: () => <span />,
            openRef: vi.fn(),
          }}
        />
      </Suspense>,
    );
    const box = await screen.findByRole('textbox', { name: 'Body' }, { timeout: 15000 });
    await waitFor(() => {
      expect(box.querySelector('ol')).not.toBeNull();
      expect(box.querySelector('ul[data-type="taskList"]')).not.toBeNull();
    });
    const type = (el: Element | null) => (el ? getComputedStyle(el).listStyleType : 'missing');
    const bullets = [...box.querySelectorAll('ul:not([data-type="taskList"])')];
    expect(type(bullets[0] ?? null)).toBe('disc');
    expect(type(box.querySelector('ul ul'))).toBe('circle');
    expect(type(box.querySelector('ol'))).toBe('decimal');
    expect(type(box.querySelector('ul[data-type="taskList"]'))).toBe('none');
  });
});
