import { readAllItems } from '@wrapt/board-engine';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockBoards, resetMockBoards } from './boards';
import {
  boardRoleFor,
  getBoardsCollabServer,
  resetMockBoardsCollab,
  syncBoardRoles,
} from './boards-collab';
import { MOCK_USERS } from './fixtures';

const required = <T>(value: T | undefined): T => {
  if (value === undefined) throw new Error('fixture missing');
  return value;
};
const [maya, tom] = [required(MOCK_USERS[0]).user.id, required(MOCK_USERS[1]).user.id];

beforeEach(() => {
  resetMockBoards();
  resetMockBoardsCollab();
});
afterEach(() => {
  resetMockBoardsCollab();
});

describe('the mock boards socket (BD3 T3)', () => {
  it('seeds a board with items from the fictional retrospective, frame and connector included', () => {
    const board = required([...mockBoards.boards.values()].find((b) => b.itemCount > 0));
    const items = readAllItems(getBoardsCollabServer().doc(board.id));
    expect(items.map((i) => i.t)).toEqual(
      expect.arrayContaining(['sticky', 'text', 'shape', 'card', 'frame', 'connector']),
    );
    expect(items.find((i) => i.t === 'text')?.text).toBe('Sprint retrospective');
  });

  it('gives an empty board a document without items', () => {
    const board = required([...mockBoards.boards.values()][0]);
    board.itemCount = 0;
    expect(readAllItems(getBoardsCollabServer().doc(board.id))).toEqual([]);
  });

  it('maps the REST roles: owner stays owner (the server name), org role to the organisation, none for outsiders', () => {
    const board = required([...mockBoards.boards.values()][0]);
    expect(boardRoleFor(board, board.ownerId)).toBe('owner');
    board.visibility = 'restricted';
    board.members.clear();
    const outsider = board.ownerId === maya ? tom : maya;
    expect(boardRoleFor(board, outsider)).toBeNull();
    board.members.set(outsider, 'viewer');
    expect(boardRoleFor(board, outsider)).toBe('viewer');
    board.members.set(outsider, 'owner');
    expect(boardRoleFor(board, outsider)).toBe('owner');
    board.members.set(outsider, 'viewer');
    syncBoardRoles(board);
  });

  it('seeds a board created after the server started on the next call', () => {
    const server = getBoardsCollabServer();
    const row = required([...mockBoards.boards.values()][0]);
    const copy = { ...row, id: '0198f0c0-3000-7000-8000-00000000ffff', key: 'B-999', itemCount: 0 };
    mockBoards.boards.set('B-999', copy);
    expect(getBoardsCollabServer()).toBe(server);
    expect(readAllItems(server.doc(copy.id))).toEqual([]);
  });
});
