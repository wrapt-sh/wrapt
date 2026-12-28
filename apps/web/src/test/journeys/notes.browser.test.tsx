import { RichTextEditor } from '@wrapt/editor';
import { createCollabClient, type WraptYProvider } from '@wrapt/editor/provider';
import { render, screen, waitFor } from '@testing-library/react';
import { Suspense, useState, type ReactElement } from 'react';
import { userEvent } from 'vitest/browser';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { collabUrlAs, getCollabServer, resetMockCollab } from '@/mocks/collab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes, resetMockNotes } from '@/mocks/notes';
import { resetMockTasks } from '@/mocks/tasks';
import { runAxe } from '../axe';
import { closeTabCollab } from '../notes/clock';
import { resetWorld, startApp, stopAllApps } from './widget-app';

/*
 * Two people on one page over the MSW worker (WK2b G2): Maya has the real Notes screen; Tom is a
 * second collaboration client on the same mock socket (`?as=`), with his own `note` editor and a
 * save indicator read from his provider. Real keystrokes in both.
 */

const TOM = (MOCK_USERS[1] ?? never()).user;

function never(): never {
  throw new Error('mock user missing');
}

const MOD = navigator.platform.includes('Mac') ? 'Meta' : 'Control';
/** Clicks the editor and moves the caret to the end of the document (Home and End scroll on a Mac). */
async function caretAtEnd(box: HTMLElement): Promise<void> {
  // The other editor's toolbar docks over the bottom of the viewport while it has focus, where
  // the automated click scrolls this one to; leave that editor first.
  if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  await userEvent.click(box);
  await userEvent.keyboard(`{${MOD}>}{${MOD === 'Meta' ? 'ArrowDown' : 'End'}}{/${MOD}}`);
}

let tomProvider: WraptYProvider | undefined;
let stopTom: (() => void) | undefined;

function TomScreen({ id }: { id: string }): ReactElement {
  const [state, setState] = useState('…');
  const [client] = useState(() => createCollabClient({ url: collabUrlAs(TOM.id) }));
  const [collab] = useState(() => ({
    docRef: id,
    user: { id: TOM.id, name: TOM.display_name },
    connect: (session: Parameters<typeof client.connector>[0]) => {
      const provider = client.connector(session);
      tomProvider = provider;
      provider.subscribeExtra(() => {
        setState(provider.saveState === 'saved' ? 'Saved' : provider.saveState);
      });
      stopTom = () => {
        client.close();
      };
      return provider;
    },
  }));
  return (
    <main aria-label="Tom's screen">
      <p role="status" data-testid="tom-save">
        {state}
      </p>
      <Suspense fallback={<p>loading</p>}>
        <RichTextEditor
          preset="note"
          ariaLabel="Tom's page body"
          collab={collab}
          services={{
            searchRefs: () => Promise.resolve([]),
            searchPeople: () => Promise.resolve([]),
            renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
            openRef: vi.fn(),
          }}
        />
      </Suspense>
    </main>
  );
}

beforeEach(async () => {
  await resetWorld();
  resetMockNotes();
  resetMockTasks();
  resetMockCollab();
  closeTabCollab();
});
afterEach(() => {
  stopTom?.();
  stopTom = undefined;
  tomProvider = undefined;
  stopAllApps();
  closeTabCollab();
  resetMockCollab();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

describe('two people on a Notes page (WK2b G2)', () => {
  it('shows what Maya types to Tom and what Tom types to Maya, saves both, and passes axe', async () => {
    const note = mockNotes.notes.get('N-6');
    if (!note) throw new Error('fixture missing');
    const app = await startApp('/notes/N-6');
    const maya = await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(maya).toHaveAttribute('contenteditable', 'true');
    });
    const tomView = render(<TomScreen id={note.id} />);
    const tom = await screen.findByRole('textbox', { name: "Tom's page body" }, { timeout: 15000 });
    await waitFor(
      () => {
        expect(tom).toHaveAttribute('aria-readonly', 'false');
      },
      { timeout: 15000 },
    );

    // Maya types, Tom sees it.
    await userEvent.click(maya);
    await userEvent.keyboard('Maya wrote this. ');
    await waitFor(
      () => {
        expect(tom.textContent).toContain('Maya wrote this.');
      },
      { timeout: 10000 },
    );

    // Tom types a reference, Maya sees a chip.
    await caretAtEnd(tom);
    await userEvent.keyboard(' See [[[[T-1]]'); // user-event types `[[` as one literal bracket
    await waitFor(
      () => {
        expect(maya.querySelector('[data-type="entity-ref"][data-ref="T-1"]')).not.toBeNull();
      },
      { timeout: 10000 },
    );

    // Maya sees Tom's caret under his name.
    await waitFor(
      () => {
        expect(maya.querySelector('.wrapt-caret__label')).toHaveTextContent(TOM.display_name);
      },
      { timeout: 10000 },
    );

    // Maya mentions Tom, Tom sees a mention.
    await caretAtEnd(maya);
    await userEvent.keyboard('{Enter}@tom ');
    await waitFor(
      () => {
        expect(tom.querySelector('[data-type="mention"][data-handle="tom"]')).not.toBeNull();
      },
      { timeout: 10000 },
    );

    // Both screens settle on "Saved" (the mock server acknowledges on its own).
    await waitFor(
      () => {
        expect(document.querySelector('[data-slot="save-indicator"]')).toHaveTextContent('Saved');
        expect(screen.getByTestId('tom-save')).toHaveTextContent('Saved');
      },
      { timeout: 15000 },
    );
    expect(tomProvider?.unpersisted).toBe(false);
    expect(getCollabServer().socketCount()).toBeGreaterThanOrEqual(2);

    expect(await runAxe(app.container)).toEqual([]);
    expect(await runAxe(tomView.container)).toEqual([]);
  }, 60_000);
});
