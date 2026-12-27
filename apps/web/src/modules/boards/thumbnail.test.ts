import type { BoardItem } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { boardItem, itemId } from './canvas/test-support';
import type { ExportCanvas } from './canvas/export-png';
import {
  createThumbnailScheduler,
  renderBoardThumbnail,
  THUMBNAIL_FILE_NAME,
  THUMBNAIL_HEIGHT,
  THUMBNAIL_IDLE_MS,
  THUMBNAIL_MIN_INTERVAL_MS,
  THUMBNAIL_WIDTH,
  thumbnailItems,
  thumbnailView,
  writeBoardThumbnail,
} from './thumbnail';

const sticky = (n: number, x: number, y: number): BoardItem =>
  boardItem({
    t: 'sticky',
    id: itemId(n),
    g: [x, y, 100, 100, 0, null],
    z: `a${String(n)}`,
    text: `note ${String(n)}`,
  });

const refCard = (n: number): BoardItem =>
  boardItem({
    t: 'ref_card',
    id: itemId(n),
    g: [300, 0, 200, 100, 0, null],
    z: `b${String(n)}`,
    text: 'Secret roadmap',
    d: { ref: 'T-99', title: 'Secret roadmap', status: 'Done', owner: 'Maya Lind' },
  });

function fakeCanvas() {
  const ctx = new RecordingContext();
  const made: { width: number; height: number }[] = [];
  const blob = new Blob(['png'], { type: 'image/png' });
  const createCanvas = (width: number, height: number): ExportCanvas => {
    made.push({ width, height });
    return {
      width,
      height,
      getContext: () => ctx,
      toBlob: (done) => {
        done(blob);
      },
    };
  };
  return { ctx, made, blob, createCanvas };
}

describe('the thumbnail projection (Review B2)', () => {
  it('keeps the place and size of a Wrapt card but drops everything it says', () => {
    const [note, card] = thumbnailItems([sticky(1, 0, 0), refCard(2)]);
    expect(note?.text).toBe('note 1');
    expect(card?.t).toBe('ref_card');
    expect(card?.g).toEqual([300, 0, 200, 100, 0, null]);
    expect(card?.d).toEqual({});
    expect(card?.text).toBe('');
    expect(JSON.stringify(card)).not.toMatch(/Secret|T-99|Done|Maya/);
  });

  it('never paints a card title, ref, status or owner, whoever draws it', async () => {
    const drawing = fakeCanvas();
    await renderBoardThumbnail([sticky(1, 0, 0), refCard(2)], {
      createCanvas: drawing.createCanvas,
    });
    const texts = drawing.ctx.named('fillText').map((call) => String(call.args[0]));
    expect(texts.join(' ')).toContain('note 1');
    expect(texts.join(' ')).not.toMatch(/Secret|T-99|Done|Maya|Unavailable/);
  });

  it('draws 640x400 and fills it with the board centered', async () => {
    const drawing = fakeCanvas();
    const blob = await renderBoardThumbnail([sticky(1, 0, 0), sticky(2, 300, 100)], {
      createCanvas: drawing.createCanvas,
    });
    expect(blob).toBe(drawing.blob);
    expect(drawing.made).toEqual([{ width: THUMBNAIL_WIDTH, height: THUMBNAIL_HEIGHT }]);
    const { view, scale } = thumbnailView({ x: 10, y: 20, w: 800, h: 100 });
    expect(view.w * scale).toBeCloseTo(THUMBNAIL_WIDTH);
    expect(view.h * scale).toBeCloseTo(THUMBNAIL_HEIGHT);
    // Centered: the same margin on both sides of the narrow axis.
    expect(view.y - 20).toBeCloseTo(-(view.y + view.h - 120));
  });

  it('draws nothing for an empty board', async () => {
    const drawing = fakeCanvas();
    expect(await renderBoardThumbnail([], { createCanvas: drawing.createCanvas })).toBeNull();
    expect(drawing.made).toEqual([]);
  });
});

describe('writing the thumbnail', () => {
  it('uploads the picture, then sets it by file id', async () => {
    const drawing = fakeCanvas();
    const order: string[] = [];
    const upload = vi.fn((_key: string, file: File) => {
      order.push(`upload:${file.name}:${file.type}`);
      return Promise.resolve({ id: 'f-1' });
    });
    const put = vi.fn((_key: string, fileId: string) => {
      order.push(`put:${fileId}`);
      return Promise.resolve({});
    });
    const wrote = await writeBoardThumbnail('B-7', [sticky(1, 0, 0)], {
      createCanvas: drawing.createCanvas,
      upload,
      put,
    });
    expect(wrote).toBe(true);
    expect(order).toEqual([`upload:${THUMBNAIL_FILE_NAME}:image/png`, 'put:f-1']);
    expect(upload.mock.calls[0]?.[0]).toBe('B-7');
    expect(put.mock.calls[0]?.[0]).toBe('B-7');
  });

  it('does not set the thumbnail when the upload fails', async () => {
    const put = vi.fn(() => Promise.resolve({}));
    await expect(
      writeBoardThumbnail('B-7', [sticky(1, 0, 0)], {
        createCanvas: fakeCanvas().createCanvas,
        upload: () => Promise.reject(new Error('boom')),
        put,
      }),
    ).rejects.toThrow('boom');
    expect(put).not.toHaveBeenCalled();
  });

  it('writes nothing for an empty board', async () => {
    const upload = vi.fn(() => Promise.resolve({ id: 'f' }));
    expect(await writeBoardThumbnail('B-7', [], { upload })).toBe(false);
    expect(upload).not.toHaveBeenCalled();
  });
});

describe('the thumbnail scheduler', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-01T10:00:00Z'));
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  const make = (over: Partial<Parameters<typeof createThumbnailScheduler>[0]> = {}) => {
    const write = vi.fn(() => Promise.resolve());
    const onWritten = vi.fn();
    const onError = vi.fn();
    const scheduler = createThumbnailScheduler({
      write,
      canWrite: () => true,
      onWritten,
      onError,
      ...over,
    });
    return { write, onWritten, onError, scheduler };
  };

  it('writes 30 s after the last edit, restarting the wait on each edit', async () => {
    const { write, scheduler, onWritten } = make();
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS - 1);
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS - 1);
    expect(write).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(write).toHaveBeenCalledTimes(1);
    expect(onWritten).toHaveBeenCalledTimes(1);
  });

  it('writes when the person leaves, only if something changed', () => {
    const quiet = make();
    quiet.scheduler.flush();
    expect(quiet.write).not.toHaveBeenCalled();
    const edited = make();
    edited.scheduler.noteEdit();
    edited.scheduler.flush();
    expect(edited.write).toHaveBeenCalledTimes(1);
  });

  it('writes at most once a minute: an idle write waits for the minute, a leaving one is dropped', async () => {
    const { write, scheduler } = make();
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS);
    expect(write).toHaveBeenCalledTimes(1);
    // A second edit: its idle timer fires 30 s later, 30 s into the minute.
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS);
    expect(write).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(THUMBNAIL_MIN_INTERVAL_MS - THUMBNAIL_IDLE_MS);
    expect(write).toHaveBeenCalledTimes(2);
    // Leaving inside the minute writes nothing.
    scheduler.noteEdit();
    scheduler.flush();
    expect(write).toHaveBeenCalledTimes(2);
  });

  it('never writes for a viewer, a commenter or a read-only session', async () => {
    const { write, scheduler } = make({ canWrite: () => false });
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS * 4);
    scheduler.flush();
    expect(write).not.toHaveBeenCalled();
  });

  it('swallows a failed write, reports it, and keeps working', async () => {
    const write = vi
      .fn<() => Promise<void>>()
      .mockRejectedValueOnce(new Error('upload failed'))
      .mockResolvedValue(undefined);
    const { scheduler, onError, onWritten } = make({ write });
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(onWritten).not.toHaveBeenCalled();
    scheduler.noteEdit();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_MIN_INTERVAL_MS);
    expect(write).toHaveBeenCalledTimes(2);
    expect(onWritten).toHaveBeenCalledTimes(1);
  });

  it('does not run a write while another is in flight', () => {
    let finish: () => void = () => undefined;
    const write = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    const { scheduler } = make({ write });
    scheduler.noteEdit();
    scheduler.flush();
    scheduler.noteEdit();
    scheduler.flush();
    expect(write).toHaveBeenCalledTimes(1);
    finish();
  });

  it('does nothing after dispose', async () => {
    const { write, scheduler } = make();
    scheduler.noteEdit();
    scheduler.dispose();
    await vi.advanceTimersByTimeAsync(THUMBNAIL_IDLE_MS * 2);
    scheduler.noteEdit();
    scheduler.flush();
    expect(write).not.toHaveBeenCalled();
  });
});
