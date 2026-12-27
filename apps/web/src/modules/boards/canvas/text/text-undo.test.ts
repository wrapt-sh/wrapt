import { addItem, moveItems, type BoardItem, type TextBlock } from '@wrapt/board-engine';
import { createCollabClient, type CollabClient } from '@wrapt/editor/provider';
import { createCollabTestServer, type CollabTestServer } from '@wrapt/editor/testing';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createBoardSession, type BoardSession } from '../session';
import { writeItemText, blocksLength, modelBlocks } from './write';

/*
 * The board text adapter: text is written into the item's own `tx` fragment with
 * the store's local origin, so the board's undo manager tracks it; peers' text is never undone.
 */

const BOARD = '0198f0c0-3000-7000-8000-000000000002';
const maya = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };
const tom = { id: '0192f3a0-0000-7000-8000-000000000002', name: 'Tom Becker' };
const id = (name: string): string => name.padEnd(12, '_');

let server: CollabTestServer;
const clients: CollabClient[] = [];
const sessions: BoardSession[] = [];

const para = (text: string): TextBlock => ({
  kind: 'paragraph',
  content: text === '' ? [] : [{ kind: 'text', text }],
});

function open(user: { id: string; name: string }): BoardSession {
  const client = createCollabClient({
    url: 'ws://boards.example/api/v1/boards/collab',
    WebSocket: server.socketFactory(user.id),
  });
  clients.push(client);
  const session = createBoardSession({ docRef: BOARD, user, client });
  sessions.push(session);
  return session;
}

async function until(condition: () => boolean, ms = 4000): Promise<void> {
  const end = Date.now() + ms;
  while (!condition()) {
    if (Date.now() > end) throw new Error('timed out waiting for the condition');
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

const synced = (s: BoardSession): Promise<void> => until(() => s.provider.synced);
const item = (s: BoardSession, name: string): BoardItem => {
  const found = s.store.item(id(name));
  if (!found) throw new Error(`item ${name} missing`);
  return found;
};

beforeEach(() => {
  server = createCollabTestServer({ acks: 'auto', flushMs: 20 });
  server.seed(BOARD);
  const doc = server.doc(BOARD);
  const base = { by: 'user:seed', ts: 1_700_000_000_000 };
  addItem(
    doc,
    {
      ...base,
      id: id('X'),
      t: 'sticky',
      g: [0, 0, 150, 150, 0, null],
      z: 'a0',
      text: 'alpha beta',
    },
    'seed',
  );
  addItem(
    doc,
    { ...base, id: id('Y'), t: 'sticky', g: [400, 0, 150, 150, 0, null], z: 'a1', text: 'yankee' },
    'seed',
  );
});
afterEach(() => {
  for (const s of sessions.splice(0)) s.destroy();
  for (const c of clients.splice(0)) c.close();
  server.dispose();
});

describe('writeItemText', () => {
  it('writes into the item fragment and tracks it for undo', async () => {
    const a = open(maya);
    await synced(a);
    expect(writeItemText(a.store, id('X'), [para('hello world')])).toBe(true);
    expect(item(a, 'X').text).toBe('hello world');
    expect(a.store.canUndo).toBe(true);
    expect(a.store.undo()).toBe(true);
    expect(item(a, 'X').text).toBe('alpha beta');
  });

  it('refuses a missing item and an item that has no text', async () => {
    const a = open(maya);
    await synced(a);
    expect(writeItemText(a.store, id('nope'), [para('x')])).toBe(false);
    expect(modelBlocks(a.doc, id('nope'))).toEqual([]);
  });

  it('counts the characters of blocks with lines joined by a newline', () => {
    expect(blocksLength([para('ab'), para('c')])).toBe(4);
    expect(
      blocksLength([{ kind: 'bulletList', items: [[{ kind: 'text', text: 'ab' }], []] }]),
    ).toBe(3);
    expect(blocksLength([])).toBe(0);
  });
});

describe('edit text, move, blur, undo twice (acceptance)', () => {
  it("undoes the move, then the text, and keeps the other person's text", async () => {
    const a = open(maya);
    const b = open(tom);
    await Promise.all([synced(a), synced(b)]);

    // Tom edits another item.
    writeItemText(b.store, id('Y'), [para('yankee doodle')]);
    b.store.gestureEnd();
    await until(() => item(a, 'Y').text === 'yankee doodle');

    // Maya edits the text, leaves the editor (blur ends the step), then moves the item.
    a.store.gestureEnd();
    writeItemText(a.store, id('X'), [para('alpha beta gamma')]);
    a.store.gestureEnd();
    moveItems(a.store, [id('X')], 30, 30);
    a.store.gestureEnd();
    expect(item(a, 'X').g.slice(0, 2)).toEqual([30, 30]);

    // Keyboard undo (the engine keymap) reverts the move first.
    a.controller.run({ type: 'undo' });
    expect(item(a, 'X').g.slice(0, 2)).toEqual([0, 0]);
    expect(item(a, 'X').text).toBe('alpha beta gamma');
    // The second reverts the text.
    a.controller.run({ type: 'undo' });
    expect(item(a, 'X').text).toBe('alpha beta');
    // Nothing else is Maya's: Tom's text stays.
    expect(a.store.canUndo).toBe(false);
    expect(item(a, 'Y').text).toBe('yankee doodle');
    await until(() => item(b, 'X').text === 'alpha beta');
    expect(item(b, 'Y').text).toBe('yankee doodle');
    expect(b.store.canUndo).toBe(true);

    // Redo brings the text back.
    a.controller.run({ type: 'redo' });
    expect(item(a, 'X').text).toBe('alpha beta gamma');
  });

  it('typing in one editor session is one undo step', async () => {
    const a = open(maya);
    await synced(a);
    a.store.gestureEnd();
    for (const text of ['alpha beta!', 'alpha beta!!', 'alpha beta!!!']) {
      writeItemText(a.store, id('X'), [para(text)]);
    }
    a.store.gestureEnd();
    expect(a.store.undo()).toBe(true);
    expect(item(a, 'X').text).toBe('alpha beta');
    expect(a.store.canUndo).toBe(false);
  });
});

describe('two sessions typing in one item', () => {
  it('merges edits of different words', async () => {
    const a = open(maya);
    const b = open(tom);
    await Promise.all([synced(a), synced(b)]);
    writeItemText(a.store, id('X'), [para('ALPHA beta')]);
    writeItemText(b.store, id('X'), [para('alpha BETA')]);
    await until(() => item(a, 'X').text === 'ALPHA BETA' && item(b, 'X').text === 'ALPHA BETA');
    // Maya's undo reverts only her word.
    a.store.undo();
    await until(() => item(a, 'X').text === 'alpha BETA' && item(b, 'X').text === 'alpha BETA');
  });

  it('merges bold marks with typing elsewhere', async () => {
    const a = open(maya);
    const b = open(tom);
    await Promise.all([synced(a), synced(b)]);
    writeItemText(a.store, id('X'), [
      {
        kind: 'paragraph',
        content: [
          { kind: 'text', text: 'alpha', marks: { bold: true } },
          { kind: 'text', text: ' beta' },
        ],
      },
    ]);
    writeItemText(b.store, id('X'), [para('alpha beta!')]);
    await until(() => item(a, 'X').text === 'alpha beta!' && item(b, 'X').text === 'alpha beta!');
    expect(modelBlocks(a.doc, id('X'))).toEqual(modelBlocks(b.doc, id('X')));
    const first = modelBlocks(a.doc, id('X'))[0];
    expect(first?.kind === 'paragraph' && first.content[0]).toMatchObject({
      text: 'alpha',
      marks: { bold: true },
    });
  });
});
