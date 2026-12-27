import { yDocToJSON } from '@wrapt/editor/collab';
import { serializeMarkdown } from '@wrapt/editor/markdown';
import { screen, waitFor, within } from '@testing-library/react';
import { userEvent } from 'vitest/browser';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { configureMockCollab, getCollabServer, resetMockCollab } from '@/mocks/collab';
import { mockNotes, resetMockNotes } from '@/mocks/notes';
import { resetMockTasks } from '@/mocks/tasks';
import { closeTabCollab } from './clock';
import { MAYA, resetWorld, startApp, stopAllApps } from '../journeys/widget-app';

/*
 * The page body in real Chromium (WK2b E2): real keystrokes in the `note` editor reach the mock
 * collaboration socket, the indicator reads "Saving…" and then "Saved", and the server's document
 * holds the text.
 *
 * The server acknowledges only when the test says so (`acks: 'manual'`). With automatic
 * acknowledgements "Saving…" lasts about 250 ms after the first keystroke, and typing a sentence
 * through the real keyboard can take longer than that on a slow runner, so the indicator was
 * already back at "Saved" when the test began to look for "Saving…". The indicator keeps the word
 * "Saved" in the page at rest (screen readers), so its state is read from `data-state`.
 */

beforeEach(async () => {
  await resetWorld();
  resetMockNotes();
  resetMockTasks();
  resetMockCollab();
  closeTabCollab();
});
afterEach(() => {
  stopAllApps();
  closeTabCollab();
  resetMockCollab();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

const serverText = (id: string): string => serializeMarkdown(yDocToJSON(getCollabServer().doc(id)));

describe('the page body (WK2b E2)', () => {
  it('saves what a person types: Saving…, then Saved, and the server holds the text', async () => {
    configureMockCollab({ acks: 'manual' });
    await startApp('/notes/N-6');
    const note = mockNotes.notes.get('N-6');
    if (!note) throw new Error('fixture missing');
    const indicatorState = (): string | null =>
      document.querySelector('[data-slot="save-indicator"]')?.getAttribute('data-state') ?? null;
    const body = await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(body).toHaveAttribute('contenteditable', 'true');
    });
    // The page is open for editing once the server's text is in the editor.
    await within(body).findByText(/weekly sync notes/i);
    // Acknowledge what the editor wrote on opening (block ids) until the page is at rest.
    await waitFor(() => {
      getCollabServer().ack(note.id, MAYA);
      expect(indicatorState()).toBe('saved');
    });
    await userEvent.click(body);
    await userEvent.keyboard('Typed by hand: ');
    await waitFor(() => {
      expect(indicatorState()).toBe('saving');
    });
    await screen.findByText('Saving…');
    // Acknowledge once the server has the update; an ack that comes first leaves it unsent.
    await waitFor(() => {
      expect(serverText(note.id)).toContain('Typed by hand:');
    });
    await waitFor(() => {
      getCollabServer().ack(note.id, MAYA);
      expect(indicatorState()).toBe('saved');
    });
  }, 30_000);

  it('has no formatting dock: the page body is a quiet block (UI5 A5), and focus does not move the text', async () => {
    await startApp('/notes/N-6');
    const body = await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(body).toHaveAttribute('contenteditable', 'true');
    });
    await screen.findByText('Saved', undefined, { timeout: 5000 });
    const firstPara = (): HTMLElement => {
      const found = document.querySelector<HTMLElement>('[aria-label="Page body"] p');
      if (!found) throw new Error('the body has no paragraph');
      return found;
    };
    const docTop = (el: HTMLElement): number => {
      let top = el.getBoundingClientRect().top;
      for (let up = el.parentElement; up; up = up.parentElement) top += up.scrollTop;
      return top;
    };
    const restTop = docTop(firstPara());
    await userEvent.click(body);
    expect(document.querySelector('[role="group"][aria-label="Formatting"]')).toBeNull();
    expect(docTop(firstPara())).toBe(restTop);
  }, 30_000);
});
