import type { BoardItem } from '@wrapt/board-engine';
import { DARK_THEME, LIGHT_THEME } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { describe, expect, it, vi } from 'vitest';
import { exportBoardPdf } from './export-pdf';
import type { ExportCanvas } from './export-png';
import { boardItem, itemId } from './test-support';

const OPTIONS = {
  mode: 'frames' as const,
  includeUnpresented: false,
  theme: LIGHT_THEME,
  title: 'Sprint plan',
};

function frame(n: number, x: number, y: number, title: string, pr: string | null): BoardItem {
  return boardItem({
    t: 'frame',
    id: itemId(n),
    g: [x, y, 400, 200, 0, null],
    z: `a${String(n)}`,
    d: { title },
    pr,
  });
}

function sticky(n: number, x: number, y: number, parent: number | null = null): BoardItem {
  return boardItem({
    t: 'sticky',
    id: itemId(n),
    g: [x, y, 100, 100, 0, parent === null ? null : itemId(parent)],
    z: `b${String(n)}`,
    text: `note ${String(n)}`,
  });
}

function fakeCanvases() {
  const made: { width: number; height: number; ctx: RecordingContext; types: string[] }[] = [];
  const qualities: (number | undefined)[] = [];
  const createCanvas = (width: number, height: number): ExportCanvas => {
    const ctx = new RecordingContext();
    const entry = { width, height, ctx, types: [] as string[] };
    made.push(entry);
    return {
      width,
      height,
      getContext: () => ctx,
      toBlob: (done, type, quality) => {
        entry.types.push(type ?? '');
        qualities.push(quality);
        done(new Blob([new Uint8Array([0xff, 0xd8, 0xff, 0xd9])], { type: type ?? '' }));
      },
    };
  };
  return { made, qualities, createCanvas };
}

async function text(blob: Blob): Promise<string> {
  return new TextDecoder('latin1').decode(await blob.arrayBuffer());
}

const items = [
  frame(1, 0, 0, 'Late', null),
  frame(2, 0, 500, 'Second', 'a2'),
  frame(3, 0, 1000, 'First', 'a1'),
  sticky(4, 10, 10, 3),
  sticky(5, 10, 10, 2),
  sticky(6, 2000, 0),
];

describe('PDF export (BD7b C2)', () => {
  it('paints the white pages with the light palette even when the app is dark', async () => {
    const colours = async (theme: typeof LIGHT_THEME): Promise<string[]> => {
      const fake = fakeCanvases();
      const own = [
        frame(1, 0, 0, 'Page', 'a1'),
        boardItem({
          t: 'text',
          id: itemId(2),
          g: [10, 10, 200, 40, 0, itemId(1)],
          z: 'b2',
          text: 'free text',
        }),
      ];
      await exportBoardPdf(own, { ...OPTIONS, theme }, { createCanvas: fake.createCanvas });
      return (fake.made[0]?.ctx.named('fillText') ?? []).map((call) => call.state.fillStyle);
    };
    const light = await colours(LIGHT_THEME);
    const dark = await colours(DARK_THEME);
    expect(light.length).toBeGreaterThan(0);
    expect(dark).toEqual(light);
  });

  it('makes one page per presented frame in presentation order, at 2x', async () => {
    const fake = fakeCanvases();
    const blob = await exportBoardPdf(items, OPTIONS, { createCanvas: fake.createCanvas });
    expect(blob.type).toBe('application/pdf');
    const pdf = await text(blob);
    expect(pdf.startsWith('%PDF-1.4')).toBe(true);
    expect(pdf).toContain('/Count 2');
    expect(pdf).toContain('/Title (Sprint plan)');
    // Frames are 400 x 200 world units: 800 x 400 px at 2x, 300 x 150 pt.
    expect(fake.made.map((m) => [m.width, m.height])).toEqual([
      [800, 400],
      [800, 400],
    ]);
    expect(pdf).toContain('/MediaBox [0 0 300 150]');
    // First's sticky (note 4) on page one, Second's (note 5) on page two.
    expect(fake.made[0]?.ctx.texts().join(' ')).toContain('note 4');
    expect(fake.made[0]?.ctx.texts().join(' ')).not.toContain('note 5');
    expect(fake.made[1]?.ctx.texts().join(' ')).toContain('note 5');
  });

  it('adds the frames outside the presentation when asked', async () => {
    const fake = fakeCanvases();
    const blob = await exportBoardPdf(
      items,
      { ...OPTIONS, includeUnpresented: true },
      { createCanvas: fake.createCanvas },
    );
    expect(await text(blob)).toContain('/Count 3');
    expect(fake.made).toHaveLength(3);
  });

  it('exports the whole board as one page', async () => {
    const fake = fakeCanvases();
    const blob = await exportBoardPdf(
      items,
      { ...OPTIONS, mode: 'board' },
      { createCanvas: fake.createCanvas },
    );
    expect(await text(blob)).toContain('/Count 1');
    expect(fake.made).toHaveLength(1);
    const texts = fake.made[0]?.ctx.texts().join(' ') ?? '';
    expect(texts).toContain('note 4');
    expect(texts).toContain('note 6');
  });

  it('falls back to the whole board when there are no frames', async () => {
    const fake = fakeCanvases();
    const blob = await exportBoardPdf([sticky(1, 0, 0), sticky(2, 300, 0)], OPTIONS, {
      createCanvas: fake.createCanvas,
    });
    expect(await text(blob)).toContain('/Count 1');
    expect(fake.made).toHaveLength(1);
  });

  it('asks for JPEG at quality 0.92 on a white background', async () => {
    const fake = fakeCanvases();
    await exportBoardPdf(items, OPTIONS, { createCanvas: fake.createCanvas });
    expect(fake.made.every((m) => m.types.length === 1 && m.types[0] === 'image/jpeg')).toBe(true);
    expect(fake.qualities.every((quality) => quality === 0.92)).toBe(true);
    for (const page of fake.made) {
      const first = page.ctx.named('fillRect')[0];
      expect(first?.args).toEqual([0, 0, page.width, page.height]);
      expect(first?.state.fillStyle).toBe('#ffffff');
      // The painter adds no background of its own over the white.
      expect(page.ctx.named('fillRect').filter((c) => c.args[2] === page.width)).toHaveLength(1);
    }
  });

  it('draws an image that fails to load as a placeholder and still exports', async () => {
    const withImages = [
      frame(1, 0, 0, 'Only', 'a1'),
      boardItem({
        t: 'image',
        id: itemId(2),
        g: [10, 10, 80, 60, 0, itemId(1)],
        d: { file: 'f-bad' },
      }),
      boardItem({
        t: 'image',
        id: itemId(3),
        g: [100, 10, 80, 60, 0, itemId(1)],
        d: { file: 'f-ok' },
      }),
    ];
    const picture = { picture: true };
    const loadImage = vi.fn((file: string) =>
      file === 'f-ok' ? Promise.resolve(picture) : Promise.reject(new Error('404')),
    );
    const fake = fakeCanvases();
    const blob = await exportBoardPdf(withImages, OPTIONS, {
      createCanvas: fake.createCanvas,
      loadImage,
    });
    expect(await text(blob)).toContain('/Count 1');
    expect(fake.made[0]?.ctx.named('drawImage').map((call) => call.args[0])).toEqual([picture]);
  });

  it('loads a picture once for all pages', async () => {
    const shared = [
      frame(1, 0, 0, 'A', 'a1'),
      frame(2, 0, 500, 'B', 'a2'),
      boardItem({ t: 'image', id: itemId(3), g: [0, 0, 80, 60, 0, itemId(1)], d: { file: 'f' } }),
      boardItem({ t: 'image', id: itemId(4), g: [0, 0, 80, 60, 0, itemId(2)], d: { file: 'f' } }),
    ];
    const loadImage = vi.fn(() => Promise.resolve({}));
    const fake = fakeCanvases();
    await exportBoardPdf(shared, OPTIONS, { createCanvas: fake.createCanvas, loadImage });
    expect(loadImage).toHaveBeenCalledTimes(1);
  });

  it('says so when no frame is in the presentation, and when the board is empty', async () => {
    const fake = fakeCanvases();
    await expect(
      exportBoardPdf([frame(1, 0, 0, 'A', null)], OPTIONS, { createCanvas: fake.createCanvas }),
    ).rejects.toThrow(/presentation/i);
    await expect(exportBoardPdf([], OPTIONS, { createCanvas: fake.createCanvas })).rejects.toThrow(
      /nothing to export/i,
    );
  });

  it('fails when the browser cannot draw or make a JPEG', async () => {
    await expect(
      exportBoardPdf(items, OPTIONS, {
        createCanvas: () => ({ width: 1, height: 1, getContext: () => null, toBlob: () => {} }),
      }),
    ).rejects.toThrow(/cannot draw/i);
    const fake = fakeCanvases();
    await expect(
      exportBoardPdf(items, OPTIONS, {
        createCanvas: (w, h) => ({
          ...fake.createCanvas(w, h),
          toBlob: (done) => {
            done(null);
          },
        }),
      }),
    ).rejects.toThrow(/PDF page/);
  });
});
