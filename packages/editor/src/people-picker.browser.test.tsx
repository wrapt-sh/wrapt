import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { RichTextEditor } from './index.ts';
import type { EditorHostServices, EditorPreset, PersonSuggestion } from './types.ts';

/** Real Chromium: real typing of `@to` and choosing a person with the keyboard (WK2b D4). */

const TIMEOUT = { timeout: 15000 };
const PEOPLE: PersonSuggestion[] = [
  { user_id: 'user-tom-becker', handle: '@tom', name: 'Tom Becker' },
  { user_id: 'user-maya-ortiz', handle: '@maya', name: 'Maya Ortiz' },
];

async function mount(preset: EditorPreset, searchPeople: EditorHostServices['searchPeople']) {
  const onChange = vi.fn<(markdown: string) => void>();
  const services: EditorHostServices = {
    searchRefs: () => Promise.resolve([]),
    searchPeople,
    renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
    openRef: vi.fn(),
  };
  render(
    <Suspense fallback={<p>loading</p>}>
      <RichTextEditor preset={preset} ariaLabel="Body" services={services} onChange={onChange} />
    </Suspense>,
  );
  const box = await screen.findByRole('textbox', { name: 'Body' }, TIMEOUT);
  return { box, onChange };
}

describe('the @ people picker in a real browser', () => {
  for (const preset of ['note', 'description'] as const) {
    it(`typing @to and choosing "Tom Becker" writes @tom in the ${preset} Markdown`, async () => {
      const search = vi.fn<EditorHostServices['searchPeople']>(() => Promise.resolve(PEOPLE));
      const { box, onChange } = await mount(preset, search);
      await userEvent.click(box);
      await userEvent.keyboard('hi @to');
      const options = await screen.findAllByRole('option', {}, TIMEOUT);
      expect(options).toHaveLength(2);
      expect(options[0]).toHaveTextContent('Tom Becker');
      expect(options[0]).toHaveTextContent('@tom');
      expect(search).toHaveBeenLastCalledWith('to', expect.any(AbortSignal));
      expect(box).toHaveAttribute('aria-expanded', 'true');
      await userEvent.click(screen.getByRole('option', { name: /Tom Becker/ }));
      // The serializer trims a trailing space, so keep typing: the space the pick inserted stays.
      await userEvent.keyboard('please');
      await waitFor(() => {
        expect(onChange.mock.calls.at(-1)?.[0]).toContain('@tom please');
      }, TIMEOUT);
      const last = onChange.mock.calls.at(-1)?.[0] ?? '';
      expect(last).not.toContain('\\@');
      expect(screen.queryByRole('listbox')).toBeNull();
    });
  }

  it('the keyboard chooses with Enter, and Escape keeps the typed text', async () => {
    const { box, onChange } = await mount('note', () => Promise.resolve(PEOPLE));
    await userEvent.click(box);
    await userEvent.keyboard('@ma');
    await screen.findAllByRole('option', {}, TIMEOUT);
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
    expect(box).toHaveTextContent('@ma');
    await userEvent.keyboard(' @ma');
    await screen.findAllByRole('option', {}, TIMEOUT);
    await userEvent.keyboard('{Enter}');
    await userEvent.keyboard('now');
    await waitFor(() => {
      expect(onChange.mock.calls.at(-1)?.[0]).toContain('@tom now');
    }, TIMEOUT);
  });
});
