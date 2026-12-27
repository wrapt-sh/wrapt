import { describe, expect, it } from 'vitest';
import { resetMockBoards } from './boards';
import { mockServer, request } from './test-helpers';

mockServer(resetMockBoards);

interface History {
  range: string;
  step_seconds: number;
  items: { at: string; peak_viewers: number; peak_editors: number }[];
}

describe('the Boards viewer history mock', () => {
  it('returns points oldest first with counts only', async () => {
    const response = await request('boards/B-7/viewers/history?range=week');
    expect(response.status).toBe(200);
    const body = (await response.json()) as History;
    expect(body.range).toBe('week');
    expect(body.items.length).toBeGreaterThan(0);
    const times = body.items.map((p) => Date.parse(p.at));
    expect(times).toEqual([...times].sort((a, b) => a - b));
    for (const point of body.items) {
      expect(Object.keys(point).sort()).toEqual(['at', 'peak_editors', 'peak_viewers']);
    }
  });

  it('defaults to a day, refuses a bad range and an unknown board', async () => {
    const day = (await (await request('boards/B-7/viewers/history')).json()) as History;
    expect(day.range).toBe('day');
    expect((await request('boards/B-7/viewers/history?range=year')).status).toBe(422);
    expect((await request('boards/B-999/viewers/history')).status).toBe(404);
  });
});
