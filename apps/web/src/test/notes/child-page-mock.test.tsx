import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { yDocToJSON } from '@wrapt/editor/collab';
import { serializeMarkdown } from '@wrapt/editor/markdown';
import { act, configure, screen, waitFor } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { getCollabServer } from '@/mocks/collab';
import { mockNotes } from '@/mocks/notes';
import { moduleRequest } from '@/shell/sdk';
import { open, setupNotesWorld } from './harness';

/*
 * The Notes mock appends a `childPage` block to the parent for every page created under it, like
 * the real backend's `notes.child_block` job: into the stored Markdown and into the live
 * collaboration document, without reseeding what people typed.
 */
setupNotesWorld();

/** `POST /api/v1/notes` through the app's transport, as the module sends it. */
async function createNote(body: { space_id: string; parent?: string; title: string }) {
  return unwrap(
    await moduleRequest<{ key: string }>('POST', '/api/v1/notes', {
      body,
      idempotencyKey: newIdempotencyKey(),
    }),
  );
}

beforeAll(() => {
  configure({ asyncUtilTimeout: 40_000 });
  vi.setConfig({ testTimeout: 15_000 });
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const note = (key: string) => {
  const found = mockNotes.notes.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};
const spaceOf = (key: string) => note(key).spaceId;

describe('a sub-page in the mock', () => {
  it('is appended to the parent as a childPage block, and the typed text stays', async () => {
    await open('/notes/N-4');
    const box = await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(box.getAttribute('contenteditable')).toBe('true');
    });
    const tip = document.querySelector<
      HTMLElement & { editor?: { commands: { insertContentAt(p: number, c: string): boolean } } }
    >('.ProseMirror')?.editor;
    act(() => {
      tip?.commands.insertContentAt(1, 'Typed before: ');
    });
    const doc = getCollabServer().doc(note('N-4').id);
    await waitFor(() => {
      expect(serializeMarkdown(yDocToJSON(doc))).toContain('Typed before:');
    });
    const created = await createNote({
      space_id: spaceOf('N-4'),
      parent: 'N-4',
      title: 'A new sub-page',
    });
    await waitFor(() => {
      const markdown = serializeMarkdown(yDocToJSON(doc));
      expect(markdown).toContain('Typed before:');
      expect(markdown).toContain(`\`\`\`harness-subpage\n${created.key}\n\`\`\``);
    });
    expect(await screen.findByText('A new sub-page')).toBeVisible();
    expect(note('N-4').markdown).toContain(created.key);
  });

  it('is appended to the stored Markdown of a parent nobody has open', async () => {
    const before = note('N-4').markdown;
    const created = await open('/notes/trash').then(() =>
      createNote({ space_id: spaceOf('N-4'), parent: 'N-4', title: 'Quiet child' }),
    );
    await waitFor(() => {
      expect(note('N-4').markdown).toContain(`\`\`\`harness-subpage\n${created.key}\n\`\`\``);
    });
    expect(note('N-4').markdown.startsWith(before.trimEnd())).toBe(true);
  });

  it('skips the job when the client already inserted the block (slash-menu Sub-page)', async () => {
    mockNotes.childBlockDelayMs = 300;
    await open('/notes/N-4');
    const box = await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(box.getAttribute('contenteditable')).toBe('true');
    });
    const tip = document.querySelector<
      HTMLElement & { editor?: { commands: { insertContent(c: unknown): boolean } } }
    >('.ProseMirror')?.editor;
    const created = await createNote({ space_id: spaceOf('N-4'), parent: 'N-4', title: 'Mine' });
    // The client inserts its own block right after the create resolves, before the job runs.
    act(() => {
      tip?.commands.insertContent({ type: 'childPage', attrs: { note_id: created.key } });
    });
    const doc = getCollabServer().doc(note('N-4').id);
    const count = () =>
      serializeMarkdown(yDocToJSON(doc)).split(`harness-subpage\n${created.key}\n`).length - 1;
    await waitFor(() => {
      expect(count()).toBe(1);
    });
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(count()).toBe(1);
    expect(note('N-4').markdown).not.toContain(`harness-subpage\n${created.key}\n`);
  });

  it('keeps one card when the system block lands before the slash menu inserts its own', async () => {
    await open('/notes/N-4');
    const box = await screen.findByRole('textbox', { name: 'Page body' });
    await waitFor(() => {
      expect(box.getAttribute('contenteditable')).toBe('true');
    });
    const tip = document.querySelector<
      HTMLElement & { editor?: { commands: { insertContentAt(p: number, c: unknown): boolean } } }
    >('.ProseMirror')?.editor;
    const created = await createNote({ space_id: spaceOf('N-4'), parent: 'N-4', title: 'Racy' });
    const doc = getCollabServer().doc(note('N-4').id);
    const marker = `harness-subpage\n${created.key}\n`;
    const count = () => serializeMarkdown(yDocToJSON(doc)).split(marker).length - 1;
    // The job (delay 0) appends first; then the client's local insert arrives.
    await waitFor(() => {
      expect(count()).toBe(1);
    });
    act(() => {
      tip?.commands.insertContentAt(1, { type: 'childPage', attrs: { note_id: created.key } });
    });
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(count()).toBe(1);
    expect(
      document.querySelectorAll(`[data-type="child-page"][data-note-id="${created.key}"]`),
    ).toHaveLength(1);
  });

  it('adds nothing for a top-level page', async () => {
    await open('/notes/trash');
    const markdowns = [...mockNotes.notes.values()].map((n) => n.markdown);
    await createNote({ space_id: spaceOf('N-4'), title: 'Top level' });
    expect([...mockNotes.notes.values()].slice(0, markdowns.length).map((n) => n.markdown)).toEqual(
      markdowns,
    );
  });
});
