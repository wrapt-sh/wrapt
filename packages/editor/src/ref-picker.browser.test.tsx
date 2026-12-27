import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import type * as Y from 'yjs';
import { RichTextEditor } from './index.ts';
import { createMemoryNetwork } from './testing/index.ts';
import type { CollabConnector, EditorHostServices, RefSuggestion } from './types.ts';

/** Real Chromium: real typing of `[[` and choosing with the keyboard (WK2b B2). */

const TIMEOUT = { timeout: 15000 };
const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };
const ROWS: RefSuggestion[] = [
  { ref: 'T-205', kind: 'task', title: 'Fix the login redirect' },
  { ref: 'N-12', kind: 'note', title: 'Login checklist' },
];

async function mountNote(searchRefs: EditorHostServices['searchRefs']) {
  const net = createMemoryNetwork();
  let captured: Y.Doc | undefined;
  const connect: CollabConnector = (session) => {
    captured = session.doc;
    return net.connect(session);
  };
  const services: EditorHostServices = {
    searchRefs,
    searchPeople: () => Promise.resolve([]),
    renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
    openRef: vi.fn(),
  };
  render(
    <Suspense fallback={<p>loading</p>}>
      <RichTextEditor
        preset="note"
        ariaLabel="Note"
        services={services}
        collab={{ docRef: 'N-1', connect, user: MAYA }}
      />
    </Suspense>,
  );
  const box = await screen.findByRole('textbox', { name: 'Note' }, TIMEOUT);
  await waitFor(() => {
    expect(box).toHaveAttribute('aria-readonly', 'false');
  }, TIMEOUT);
  const xml = (): string => {
    if (captured === undefined) throw new Error('no document yet');
    return captured.getXmlFragment('default').toJSON();
  };
  return { box, xml };
}

describe('the [[ picker in a real browser', () => {
  it('typing [[ and a query lists rows; arrows and Enter insert a chip into the shared document', async () => {
    const search = vi.fn<EditorHostServices['searchRefs']>(() => Promise.resolve(ROWS));
    const { box, xml } = await mountNote(search);
    await userEvent.click(box);
    // `[[` is user-event's escape for one `[`.
    await userEvent.keyboard('see [[[[log');
    const options = await screen.findAllByRole('option', {}, TIMEOUT);
    expect(options).toHaveLength(2);
    expect(search).toHaveBeenLastCalledWith('log', expect.any(AbortSignal));
    expect(box).toHaveAttribute('aria-expanded', 'true');
    await userEvent.keyboard('{ArrowDown}');
    await waitFor(() => {
      expect(box).toHaveAttribute('aria-activedescendant', options[1]?.id);
    });
    await userEvent.keyboard('{Enter}');
    await waitFor(() => {
      expect(xml()).toContain('ref="N-12"');
    }, TIMEOUT);
    expect(xml()).not.toContain('[[log');
    expect(screen.queryByRole('listbox')).toBeNull();
    expect(box).not.toHaveAttribute('aria-expanded');
    expect(box).toHaveAttribute('role', 'textbox');
  });

  it('Escape closes the list and keeps the typed text', async () => {
    const { box } = await mountNote(() => Promise.resolve(ROWS));
    await userEvent.click(box);
    await userEvent.keyboard('[[[[lo');
    await screen.findAllByRole('option', {}, TIMEOUT);
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
    expect(box).toHaveTextContent('[[lo');
  });
});
