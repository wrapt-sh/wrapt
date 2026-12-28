import { render, screen, waitFor } from '@testing-library/react';
import { Suspense, useMemo, useState, type ReactElement } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { RichTextEditor } from '../index.ts';
import type { EditorHostServices } from '../types.ts';
import { createCollabClient, type CollabClient, type WraptYProvider } from '../provider/index.ts';
import { createCollabTestServer, type CollabTestServer } from '../testing/index.ts';
import { MOD_KEY, plainText } from '../test/browser-utils.ts';
import { userSlot } from './index.ts';

/*
 * Two people on one page in real Chromium (WK2b G1): two `note` editors, each with its own
 * collaboration client, over the collaboration test server's in-memory sockets. Real keystrokes,
 * real focus, real computed state.
 */

const NOTE = '0198f0c0-1000-7000-8000-0000000000aa';
const MAYA = { id: 'u-maya', name: 'Maya Ortiz' };
const TOM = { id: 'u-tom', name: 'Tom Becker' };
const TIMEOUT = { timeout: 15000 };

const paragraph = (text: string) => ({ type: 'paragraph', content: [{ type: 'text', text }] });
const seedDoc = { type: 'doc', content: [paragraph('first line'), paragraph('second line')] };

const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => <span>{ref}</span>,
  openRef: vi.fn(),
};

let server: CollabTestServer;
const clients: CollabClient[] = [];
let providers: Record<string, WraptYProvider | undefined>;

function Person({ user }: { user: typeof MAYA }): ReactElement {
  // The host passes `readOnly` from the server's access, as the Notes page does.
  const [readOnly, setReadOnly] = useState(false);
  const [client] = useState(() => makeClient(user));
  const collab = useMemo(
    () => ({
      docRef: NOTE,
      user,
      connect: (session: Parameters<CollabClient['connector']>[0]) => {
        const provider = client.connector(session);
        providers[user.id] = provider;
        provider.subscribeExtra(() => {
          setReadOnly(provider.access?.readOnly === true);
        });
        return provider;
      },
    }),
    [client, user],
  );
  return (
    <section aria-label={user.name}>
      <Suspense fallback={<p>loading</p>}>
        <RichTextEditor
          preset="note"
          ariaLabel={user.name}
          services={services}
          readOnly={readOnly}
          collab={collab}
        />
      </Suspense>
    </section>
  );
}
function makeClient(user: typeof MAYA): CollabClient {
  const client = createCollabClient({
    url: 'ws://collab.example/api/v1/collab',
    WebSocket: server.socketFactory(user.id),
    backoff: { baseMs: 1500, maxMs: 1500, jitter: 0 },
  });
  clients.push(client);
  return client;
}

// One component instance per person: the client must outlive re-renders.
function Pair(): ReactElement {
  return (
    <>
      <Person user={MAYA} />
      <Person user={TOM} />
    </>
  );
}

async function editable(name: string): Promise<HTMLElement> {
  const box = await screen.findByRole('textbox', { name }, TIMEOUT);
  await waitFor(() => {
    expect(box).toHaveAttribute('aria-readonly', 'false');
  }, TIMEOUT);
  return box;
}

async function mountPair(acks: 'auto' | 'manual' = 'auto') {
  server = createCollabTestServer({ acks, flushMs: 50 });
  server.seed(NOTE, seedDoc);
  providers = {};
  render(<Pair />);
  const maya = await editable(MAYA.name);
  const tom = await editable(TOM.name);
  // `aria-readonly=false` only says the editor is mounted. Both people must also have the seeded
  // page before anyone types: an edit made on a still-empty replica merges with the seed by random
  // client id, so its place in the text (and the assertions on it) would be luck.
  await waitFor(() => {
    expect(plainText(maya)).toContain('second line');
    expect(plainText(tom)).toContain('second line');
  }, TIMEOUT);
  return { maya, tom };
}

/** Whether the caret of the focused `box` stands before or after all of its text. */
function isCaretAt(box: HTMLElement, where: 'start' | 'end'): boolean {
  const caret = window.getSelection();
  if (!caret?.focusNode || !box.contains(caret.focusNode)) return false;
  const rest = document.createRange();
  rest.selectNodeContents(box);
  if (where === 'start') rest.setEnd(caret.focusNode, caret.focusOffset);
  else rest.setStart(caret.focusNode, caret.focusOffset);
  const text = rest.cloneContents();
  for (const label of text.querySelectorAll('.wrapt-caret')) label.remove();
  return text.textContent.trim() === '';
}

/**
 * Puts the caret at the start or the end of the document: click the box, then the platform's key,
 * again if the editor put the caret of the click back in between.
 */
async function caretAt(box: HTMLElement, where: 'start' | 'end'): Promise<void> {
  await userEvent.click(box);
  const mac = MOD_KEY === 'Meta';
  const key = mac
    ? where === 'start'
      ? 'ArrowUp'
      : 'ArrowDown'
    : where === 'start'
      ? 'Home'
      : 'End';
  await waitFor(async () => {
    await userEvent.keyboard(`{${MOD_KEY}>}{${key}}{/${MOD_KEY}}`);
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    expect(isCaretAt(box, where)).toBe(true);
  }, TIMEOUT);
}

const frames = (userId: string) =>
  server.received.filter(
    (f) => f.userId === userId && f.sync === 'update' && f.frame !== undefined,
  );

beforeEach(() => {
  server = undefined as unknown as CollabTestServer;
});
afterEach(() => {
  for (const client of clients.splice(0)) client.close();
  server.dispose();
});

// The first test of the file mounts two editors cold; the default 15 s test limit equalled one
// waitFor timeout, so a slow start showed up as a bare "Test timed out" with no assertion message.
describe('two people on one page', { timeout: 40_000 }, () => {
  it('shows real keystrokes of one editor in the other', async () => {
    const { maya, tom } = await mountPair();
    await caretAt(maya, 'start');
    await userEvent.keyboard('Maya was here. ');
    await waitFor(() => {
      expect(plainText(tom)).toContain('Maya was here. first line');
    }, TIMEOUT);
    await caretAt(tom, 'end');
    await userEvent.keyboard(' Tom too.');
    await waitFor(() => {
      expect(plainText(maya)).toContain('second line Tom too.');
    }, TIMEOUT);
  });

  it('converges when both type at once in different paragraphs', async () => {
    const { maya, tom } = await mountPair();
    await caretAt(maya, 'start');
    await userEvent.keyboard('A1 ');
    await caretAt(tom, 'end');
    await userEvent.keyboard(' B1');
    await caretAt(maya, 'start');
    await userEvent.keyboard('A2 ');
    await caretAt(tom, 'end');
    await userEvent.keyboard(' B2');
    await waitFor(() => {
      expect(plainText(maya)).toBe(plainText(tom));
      expect(plainText(maya)).toContain('first line');
      expect(plainText(maya)).toContain('second line B1 B2');
    }, TIMEOUT);
    expect(plainText(maya)).toMatch(/A1/);
    expect(plainText(maya)).toMatch(/A2/);
    expect(plainText(maya)).not.toContain('Tom Becker');
  });

  it("shows the other person's caret with their name and theme slot", async () => {
    const { maya, tom } = await mountPair();
    await userEvent.click(maya);
    await userEvent.keyboard('hi');
    const label = await waitFor(() => {
      const found = tom.querySelector<HTMLElement>('.wrapt-caret__label');
      if (found === null) throw new Error('no remote caret yet');
      return found;
    }, TIMEOUT);
    expect(label).toHaveTextContent(MAYA.name);
    expect(label.closest<HTMLElement>('.wrapt-caret')?.dataset['slot']).toBe(userSlot(MAYA.id));
  });

  it('moves the save state with the server acknowledgements', async () => {
    const { maya } = await mountPair('manual');
    await waitFor(() => {
      server.ack(NOTE, MAYA.id);
      expect(providers[MAYA.id]?.saveState).toBe('saved');
    }, TIMEOUT);
    await userEvent.click(maya);
    await userEvent.keyboard('typed');
    await waitFor(() => {
      expect(providers[MAYA.id]?.saveState).toBe('saving');
    }, TIMEOUT);
    await waitFor(() => {
      expect(frames(MAYA.id).length).toBeGreaterThan(0);
    }, TIMEOUT);
    // Without acknowledgements the state stays "saving", however long the frames have been out.
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(providers[MAYA.id]?.saveState).toBe('saving');
    // The last batch of keystrokes may still be in flight; acknowledge until everything is.
    await waitFor(() => {
      server.ack(NOTE, MAYA.id);
      expect(providers[MAYA.id]?.saveState).toBe('saved');
    }, TIMEOUT);
  });

  it('keeps offline edits and converges when the socket is restored', async () => {
    const { maya, tom } = await mountPair();
    server.dropSocket(TOM.id);
    await waitFor(() => {
      expect(providers[TOM.id]?.status).not.toBe('connected');
    }, TIMEOUT);
    // Tom keeps typing with no socket; Maya types meanwhile.
    await caretAt(tom, 'end');
    await userEvent.keyboard(' offline from Tom');
    await caretAt(maya, 'start');
    await userEvent.keyboard('Maya online. ');
    expect(plainText(tom)).not.toContain('Maya online.');
    await waitFor(
      () => {
        expect(plainText(tom)).toContain('Maya online.');
        expect(plainText(maya)).toContain('offline from Tom');
      },
      { timeout: 20000 },
    );
    expect(plainText(maya)).toBe(plainText(tom));
  }, 40_000);

  it('makes the second editor read-only before its next keystroke is sent', async () => {
    const { maya, tom } = await mountPair();
    await caretAt(tom, 'end');
    await userEvent.keyboard(' allowed');
    await waitFor(() => {
      expect(plainText(maya)).toContain('allowed');
    }, TIMEOUT);
    const sent = frames(TOM.id).length;
    server.setRole(NOTE, TOM.id, 'viewer');
    await waitFor(() => {
      expect(tom).toHaveAttribute('contenteditable', 'false');
    }, TIMEOUT);
    await userEvent.keyboard(' refused');
    expect(plainText(tom)).not.toContain('refused');
    expect(plainText(maya)).not.toContain('refused');
    expect(frames(TOM.id)).toHaveLength(sent);
  });
});
