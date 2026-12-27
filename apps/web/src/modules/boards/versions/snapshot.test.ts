import { LIGHT_THEME, type BoardItem } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { describe, expect, it, vi } from 'vitest';
import { boardItem, itemId } from '../canvas/test-support';
import { loadSnapshotImages, paintSnapshot, snapshotSize } from './snapshot';

const card = (): BoardItem =>
  boardItem({
    t: 'ref_card',
    id: itemId(1),
    g: [0, 0, 280, 92, 0, null],
    d: { ref: 'T-205', title: 'SecretRoadmap' },
  });

function painted(face: (item: BoardItem) => { available: boolean; title: string }): string {
  const ctx = new RecordingContext();
  paintSnapshot(ctx, [card()], { maxWidth: 300, maxHeight: 200, ratio: 1 }, LIGHT_THEME, face);
  return JSON.stringify(ctx.calls);
}

describe('the version snapshot painter (BD4b T5)', () => {
  it('shows an unreadable card as Unavailable, never its cached title or key', () => {
    const calls = painted(() => ({ available: false, title: '' }));
    expect(calls).toContain('Unavailable');
    expect(calls).not.toContain('SecretRoadmap');
    expect(calls).not.toContain('T-205');
  });

  it('shows the live title of a readable card, not the cached one', () => {
    const calls = painted(() => ({ available: true, title: 'LiveTitle' }));
    expect(calls).toContain('LiveTitle');
    expect(calls).not.toContain('SecretRoadmap');
  });

  it('fits the content in the box, keeping its aspect ratio', () => {
    const size = snapshotSize({ x: 0, y: 0, w: 1000, h: 500 }, 300, 200, 1);
    expect(size.width).toBe(300);
    expect(size.height).toBe(150);
    expect(size.scale).toBeCloseTo(0.3);
    const tall = snapshotSize({ x: 0, y: 0, w: 100, h: 1000 }, 300, 200, 2);
    expect(tall.height).toBe(400);
    expect(tall.width).toBe(40);
  });

  it('paints nothing and reports it for an empty version', () => {
    const ctx = new RecordingContext();
    const face = () => ({ available: false, title: '' });
    expect(
      paintSnapshot(ctx, [], { maxWidth: 300, maxHeight: 200, ratio: 1 }, LIGHT_THEME, face),
    ).toBeUndefined();
    expect(ctx.calls).toEqual([]);
  });
});

describe('the images of a version snapshot (BD4b T5)', () => {
  const image = (file: string, n: number): BoardItem =>
    boardItem({
      t: 'image',
      id: itemId(n),
      g: [n * 300, 0, 200, 100, 0, null],
      d: { file, alt: 'Diagram' },
    });
  const face = () => ({ available: false, title: '' });
  const box = { maxWidth: 300, maxHeight: 200, ratio: 1 };

  it('draws an available image, and the placeholder without one', async () => {
    const items = [image('file-1', 0)];
    const bare = new RecordingContext();
    paintSnapshot(bare, items, box, LIGHT_THEME, face);
    expect(bare.named('drawImage')).toHaveLength(0);
    const images = await loadSnapshotImages(items, () => Promise.resolve('BITMAP'));
    const ctx = new RecordingContext();
    paintSnapshot(ctx, items, box, LIGHT_THEME, face, (file) => images.get(file));
    expect(ctx.named('drawImage')).toHaveLength(1);
    expect(ctx.named('drawImage')[0]?.args[0]).toBe('BITMAP');
  });

  it('loads each file once and keeps the placeholder for one that fails', async () => {
    const items = [image('good', 0), image('good', 1), image('broken', 2)];
    const load = vi.fn((file: string) =>
      file === 'good' ? Promise.resolve('BITMAP') : Promise.reject(new Error('gone')),
    );
    const images = await loadSnapshotImages(items, load);
    expect(load).toHaveBeenCalledTimes(2);
    expect([...images.keys()]).toEqual(['good']);
    const ctx = new RecordingContext();
    paintSnapshot(ctx, items, box, LIGHT_THEME, face, (file) => images.get(file));
    expect(ctx.named('drawImage')).toHaveLength(2);
    expect(ctx.texts()).toContain('Diagram');
  });
});
