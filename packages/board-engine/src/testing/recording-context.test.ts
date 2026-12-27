import { describe, it, expect } from 'vitest';
import { RecordingContext } from './recording-context.ts';

describe('RecordingContext', () => {
  it('records calls with the state at that moment and restores state', () => {
    const ctx = new RecordingContext();
    ctx.fillStyle = '#111111';
    ctx.save();
    ctx.fillStyle = '#222222';
    ctx.setLineDash([4, 2]);
    ctx.fillRect(1, 2, 3, 4);
    ctx.restore();
    ctx.fillRect(5, 6, 7, 8);
    const rects = ctx.named('fillRect');
    expect(rects[0]?.state.fillStyle).toBe('#222222');
    expect(rects[0]?.state.lineDash).toEqual([4, 2]);
    expect(rects[1]?.state.fillStyle).toBe('#111111');
    expect(rects[1]?.state.lineDash).toEqual([]);
    expect(ctx.names()).toEqual(['save', 'setLineDash', 'fillRect', 'restore', 'fillRect']);
  });

  it('measures 7 per character and lists texts', () => {
    const ctx = new RecordingContext();
    expect(ctx.measureText('abcd').width).toBe(28);
    ctx.fillText('hello', 0, 0);
    ctx.fillText('world', 0, 10);
    expect(ctx.texts()).toEqual(['hello', 'world']);
    ctx.clear();
    expect(ctx.calls).toEqual([]);
  });
});
