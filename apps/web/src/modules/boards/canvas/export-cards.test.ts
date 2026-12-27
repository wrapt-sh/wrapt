import type { BoardItem } from '@wrapt/board-engine';
import { LIGHT_THEME } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { describe, expect, it } from 'vitest';
import { exportBoardPng, type ExportCanvas } from './export-png';
import { boardItem, itemId } from './test-support';

const card = (): BoardItem =>
  boardItem({
    t: 'ref_card',
    id: itemId(1),
    g: [0, 0, 280, 92, 0, null],
    d: { ref: 'T-205', title: 'SecretRoadmap' },
  });

async function paintedText(face: (item: BoardItem) => { available: boolean; title: string }) {
  const ctx = new RecordingContext();
  const createCanvas = (width: number, height: number): ExportCanvas => ({
    width,
    height,
    getContext: () => ctx,
    toBlob: (done) => {
      done(new Blob(['png'], { type: 'image/png' }));
    },
  });
  await exportBoardPng(
    [card()],
    { scale: 1, transparent: false, theme: LIGHT_THEME },
    { createCanvas, cardFace: face },
  );
  return JSON.stringify(ctx.calls);
}

describe('PNG export of Wrapt cards (BD4 T4)', () => {
  it('draws the live title of a readable card', async () => {
    const calls = await paintedText(() => ({ available: true, title: 'LiveTitle' }));
    expect(calls).toContain('LiveTitle');
    expect(calls).not.toContain('SecretRoadmap');
  });

  it('draws an unreadable card as Unavailable, without the stored title or the key', async () => {
    const calls = await paintedText(() => ({ available: false, title: '' }));
    expect(calls).toContain('Unavailable');
    expect(calls).not.toContain('SecretRoadmap');
    expect(calls).not.toContain('T-205');
  });

  it('follows revocation: readable, then denied', async () => {
    let readable = true;
    const face = () =>
      readable ? { available: true, title: 'LiveTitle' } : { available: false, title: '' };
    expect(await paintedText(face)).toContain('LiveTitle');
    readable = false;
    expect(await paintedText(face)).not.toContain('LiveTitle');
  });

  it('draws nothing from the stored title when no resolver was installed', async () => {
    const ctx = new RecordingContext();
    await exportBoardPng(
      [card()],
      { scale: 1, transparent: false, theme: LIGHT_THEME },
      {
        createCanvas: (width, height) => ({
          width,
          height,
          getContext: () => ctx,
          toBlob: (done) => {
            done(new Blob(['png']));
          },
        }),
      },
    );
    expect(JSON.stringify(ctx.calls)).not.toContain('SecretRoadmap');
  });
});
