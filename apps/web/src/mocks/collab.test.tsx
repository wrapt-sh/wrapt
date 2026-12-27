import { createCollabClient, type WraptYProvider } from '@wrapt/editor/provider';
import { RichTextEditor, type EditorHostServices } from '@wrapt/editor';
import { cleanup, configure, render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { getCollabServer } from './collab';
import { mockNotes, resetMockNotes } from './notes';
import { endMockSession, startMockSession } from './state';
import { maya, mockServer, request, tom } from './test-helpers';

/*
 * The mock socket is tested through the real editor and provider: a `note` editor on the page's
 * UUID, connected to `ws://<origin>/api/v1/collab`, which MSW answers with the collab test server.
 */
mockServer(resetMockNotes);

beforeAll(() => {
  // The first test loads the editor chunk.
  configure({ asyncUtilTimeout: 5000 });
  // jsdom has no layout; ProseMirror asks the DOM for rectangles.
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => <span data-testid="chip">{ref}</span>,
  openRef: () => undefined,
};

const clients: ReturnType<typeof createCollabClient>[] = [];
afterEach(() => {
  cleanup();
  for (const client of clients.splice(0)) client.close();
});

interface Mounted {
  provider: () => WraptYProvider | undefined;
  editor: () => TipTapHandle;
  root: HTMLElement;
}
interface TipTapHandle {
  isEditable: boolean;
  commands: { insertContentAt(position: number, content: string): boolean };
}

/** Mounts a `note` editor on page `key` for the mock session user. */
function mount(key: string, user = { id: maya, name: 'Maya Lind' }): Mounted {
  const note = mockNotes.notes.get(key);
  if (!note) throw new Error(`no fixture ${key}`);
  const client = createCollabClient({ url: '/api/v1/collab' });
  clients.push(client);
  let provider: WraptYProvider | undefined;
  const { container } = render(
    <Suspense fallback={<p>Loading editor</p>}>
      <RichTextEditor
        preset="note"
        ariaLabel={`Page ${key}`}
        placeholder=""
        services={services}
        collab={{
          docRef: note.id,
          connect: (session) => {
            provider = client.connector(session);
            return provider;
          },
          user,
        }}
      />
    </Suspense>,
  );
  return {
    provider: () => provider,
    editor: () => {
      const dom = container.querySelector<HTMLElement & { editor?: TipTapHandle }>('.ProseMirror');
      if (!dom?.editor) throw new Error('no editor mounted');
      return dom.editor;
    },
    root: container,
  };
}

const content = async (key: string): Promise<string> =>
  ((await (await request(`notes/${key}/content`)).json()) as { body: string }).body;
const headingNames = (root: HTMLElement): string[] =>
  [...root.querySelectorAll('h1, h2, h3')].map((h) => h.textContent);
const paragraphs = (root: HTMLElement): string[] =>
  [...root.querySelectorAll('p')].map((p) => p.textContent);
const synced = (m: Mounted) =>
  waitFor(() => {
    expect(m.provider()?.synced).toBe(true);
  });

describe('the mock collaboration socket (WK2b D2, D15)', () => {
  it('serves a fixture page, seeded from its Markdown, to the editor', async () => {
    const m = mount('N-4');
    await synced(m);
    await waitFor(() => {
      expect(headingNames(m.root)).toEqual([
        'Plans',
        'Open questions',
        'Plan comparison',
        'Next steps',
      ]);
    });
    expect(m.provider()?.access).toEqual({ role: 'admin', readOnly: false });
    expect(screen.getAllByTestId('chip').map((c) => c.textContent)).toContain('T-1');
    expect(m.editor().isEditable).toBe(true);
  });

  it('keeps the Markdown of the page and the document in step after a person types', async () => {
    const m = mount('N-6');
    await synced(m);
    await waitFor(() => {
      expect(paragraphs(m.root)).toEqual(['A short fictional page about weekly sync notes.']);
    });
    m.editor().commands.insertContentAt(1, 'Typed: ');
    await waitFor(async () => {
      expect(await content('N-6')).toContain('Typed: A short fictional page');
    });
    // The stored Markdown of the page is the seed; the document is what the page now says.
    expect(mockNotes.notes.get('N-6')?.markdown).not.toContain('Typed:');
  });

  it('shows what one person types to a second editor on the same page', async () => {
    const first = mount('N-6');
    await synced(first);
    const second = mount('N-6');
    await synced(second);
    await waitFor(() => {
      expect(paragraphs(second.root)).toEqual(['A short fictional page about weekly sync notes.']);
    });
    first.editor().commands.insertContentAt(1, 'Hello ');
    await waitFor(() => {
      expect(paragraphs(second.root)).toEqual([
        'Hello A short fictional page about weekly sync notes.',
      ]);
    });
  });

  it('opens a viewer page read-only', async () => {
    const m = mount('N-11');
    await synced(m);
    expect(m.provider()?.access).toEqual({ role: 'viewer', readOnly: true, reason: 'role' });
    // The host passes `readOnly` from `access`; whatever is typed anyway never reaches the server.
    await waitFor(() => {
      expect(paragraphs(m.root)).toEqual([
        'A short fictional page about customer interview template.',
      ]);
    });
    m.editor().commands.insertContentAt(1, 'Sneaky ');
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(await content('N-11')).not.toContain('Sneaky');
    // A read-only session sends no Update or SyncStep2 the server would count.
    const id = mockNotes.notes.get('N-11')?.id;
    expect(
      getCollabServer().received.filter((f) => f.noteId === id && f.frame !== undefined),
    ).toEqual([]);
  });

  it('refuses a page the user cannot see, as removed', async () => {
    startMockSession(tom);
    const m = mount('N-12', { id: tom, name: 'Tom Becker' });
    await waitFor(() => {
      expect(m.provider()?.closed).toBe('removed');
    });
  });

  it('closes the socket with 4401 when nobody is signed in', async () => {
    endMockSession();
    const m = mount('N-4');
    await waitFor(() => {
      expect(m.provider()?.closed).toBe('unauthenticated');
    });
  });

  it('ends the sessions of a trashed page with closed{trashed}, subtree included', async () => {
    const parent = mount('N-2');
    const child = mount('N-4');
    await Promise.all([synced(parent), synced(child)]);
    await request('notes/N-2', 'DELETE', undefined, { 'Idempotency-Key': 'trash-1' });
    await waitFor(() => {
      expect(parent.provider()?.closed).toBe('trashed');
    });
    await waitFor(() => {
      expect(child.provider()?.closed).toBe('trashed');
    });
  });

  it('seeds a page created later, so it can be opened at once', async () => {
    getCollabServer();
    const spaces = (await (await request('notes/spaces')).json()) as {
      items: { id: string; name: string }[];
    };
    const created = await request(
      'notes',
      'POST',
      {
        space_id: spaces.items.find((s) => s.name === 'Product')?.id,
        title: 'Fresh',
        markdown: '# Fresh\n\nBody',
      },
      { 'Idempotency-Key': 'new-1' },
    );
    const note = (await created.json()) as { key: string };
    const m = mount(note.key);
    await synced(m);
    await waitFor(() => {
      expect(headingNames(m.root)).toEqual(['Fresh']);
    });
  });

  it('rewrites the document of a connected page when an :edit changes it', async () => {
    const m = mount('N-6');
    await synced(m);
    await request(
      'notes/N-6:edit',
      'POST',
      { ops: [{ op: 'append', markdown: '## Added by an edit' }] },
      { 'Idempotency-Key': 'edit-1' },
    );
    await waitFor(() => {
      expect(headingNames(m.root)).toContain('Added by an edit');
    });
  });

  it('keeps what people typed when a revert only bumps the version', async () => {
    const m = mount('N-4');
    await synced(m);
    await waitFor(() => {
      expect(paragraphs(m.root)[0]).toMatch(/^The new pricing page/);
    });
    m.editor().commands.insertContentAt(1, 'Mine: ');
    const id = mockNotes.edits[0]?.id ?? '';
    await request(`notes/N-4/edits/${id}:revert`, 'POST', undefined, {
      'Idempotency-Key': 'rev-1',
    });
    await waitFor(() => {
      expect(paragraphs(m.root)[0]).toMatch(/^Mine: The new pricing page/);
    });
  });

  it('applies the roles of a moved page: a move out of reach removes the user', async () => {
    startMockSession(tom);
    const m = mount('N-4', { id: tom, name: 'Tom Becker' });
    await synced(m);
    startMockSession(maya);
    const spaces = (await (await request('notes/spaces')).json()) as {
      items: { id: string; name: string }[];
    };
    const response = await request(
      'notes/N-2:move',
      'POST',
      {
        space_id: spaces.items.find((s) => s.name === 'Leadership')?.id,
        confirm_visibility_change: true,
      },
      { 'Idempotency-Key': 'move-1' },
    );
    expect(response.status).toBe(200);
    await waitFor(() => {
      expect(m.provider()?.closed).toBe('removed');
    });
  });
});
