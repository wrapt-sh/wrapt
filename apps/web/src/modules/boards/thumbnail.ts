import {
  exportBounds,
  exportItems,
  LIGHT_THEME,
  paintForExport,
  type BoardItem,
  type Ctx2D,
  type Rect,
} from '@wrapt/board-engine';
import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { moduleRequest, type PlatformPath } from '@/shell/sdk';
import { uploadBoardFile } from './canvas/image-upload';
import { browserCanvas, browserImage, imageFiles, type ExportDeps } from './canvas/export-png';
import type { BoardRecord } from './types';

/*
 * The board's thumbnail (BRD-FR-01, ADR-0100): drawn in the browser by the engine's Canvas 2D
 * painter, uploaded as an image file owned by the board, and set with
 * `POST /boards/{key}:setThumbnail`.
 * It is one picture shown to everyone who can read the board, so it holds nothing that depends on
 * who may read what (plan Review log B2, ADR-0008): a Wrapt card is a neutral blank card, never
 * its title, status or owner, whoever draws it.
 */

export const THUMBNAIL_WIDTH = 640;
export const THUMBNAIL_HEIGHT = 400;
export const THUMBNAIL_FILE_NAME = 'board-thumbnail.png';
/** After the last edit, the board is quiet this long before the thumbnail is written. */
export const THUMBNAIL_IDLE_MS = 30_000;
/** The thumbnail is written at most this often. */
export const THUMBNAIL_MIN_INTERVAL_MS = 60_000;

const THUMBNAIL_PATH = '/api/v1/boards/{key}:setThumbnail' satisfies PlatformPath;

/**
 * The items of the thumbnail: every `ref_card` keeps its place and size but loses its data (ref,
 * cached title), so the painter draws an empty card. Everything else is the board's own content.
 */
export function thumbnailItems(items: readonly BoardItem[]): BoardItem[] {
  return exportItems(items).map((item) =>
    item.t === 'ref_card' ? { ...item, d: {}, text: '' } : item,
  );
}

/** The world rectangle that fills 640x400 around `bounds` (centered, same scale on both axes). */
export function thumbnailView(bounds: Rect): { view: Rect; scale: number } {
  const scale = Math.min(THUMBNAIL_WIDTH / bounds.w, THUMBNAIL_HEIGHT / bounds.h);
  const w = THUMBNAIL_WIDTH / scale;
  const h = THUMBNAIL_HEIGHT / scale;
  return {
    view: { x: bounds.x - (w - bounds.w) / 2, y: bounds.y - (h - bounds.h) / 2, w, h },
    scale,
  };
}

/** Draws the board as a 640x400 PNG, or returns null for a board with nothing on it. */
export async function renderBoardThumbnail(
  items: readonly BoardItem[],
  deps: ExportDeps = {},
): Promise<Blob | null> {
  const chosen = thumbnailItems(items);
  const bounds = exportBounds(chosen, {});
  if (chosen.length === 0 || !bounds) return null;
  const { view, scale } = thumbnailView(bounds);
  const loadImage = deps.loadImage ?? browserImage;
  const files = imageFiles(chosen);
  const loaded = await Promise.allSettled(files.map((file) => loadImage(file)));
  const images = new Map<string, unknown>();
  loaded.forEach((result, index) => {
    const file = files[index];
    if (file !== undefined && result.status === 'fulfilled') images.set(file, result.value);
  });
  const canvas = (deps.createCanvas ?? browserCanvas)(THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT);
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('This browser cannot draw the image.');
  paintForExport(ctx as Ctx2D, chosen, view, scale, {
    theme: LIGHT_THEME,
    transparent: false,
    board: chosen,
    resolveImage: (file) => images.get(file),
  });
  return new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((blob) => {
      if (blob) resolve(blob);
      else reject(new Error('The browser could not make a PNG.'));
    }, 'image/png');
  });
}

/** `POST /api/v1/boards/{key}:setThumbnail`: sets the board's thumbnail file (editors only). */
export async function putBoardThumbnail(boardKey: string, fileId: string): Promise<BoardRecord> {
  return unwrap(
    await moduleRequest<BoardRecord>('POST', THUMBNAIL_PATH, {
      pathParams: { key: boardKey },
      body: { file_id: fileId },
      idempotencyKey: newIdempotencyKey(),
    }),
  );
}

export interface WriteThumbnailDeps extends ExportDeps {
  upload?: (boardKey: string, file: File) => Promise<{ id: string }>;
  put?: (boardKey: string, fileId: string) => Promise<unknown>;
}

/** Draws, uploads, then sets the thumbnail, in that order. An empty board writes nothing. */
export async function writeBoardThumbnail(
  boardKey: string,
  items: readonly BoardItem[],
  deps: WriteThumbnailDeps = {},
): Promise<boolean> {
  const blob = await renderBoardThumbnail(items, deps);
  if (blob === null) return false;
  const file = new File([blob], THUMBNAIL_FILE_NAME, { type: 'image/png' });
  const uploaded = await (deps.upload ?? uploadBoardFile)(boardKey, file);
  await (deps.put ?? putBoardThumbnail)(boardKey, uploaded.id);
  return true;
}

export interface ThumbnailSchedulerOptions {
  /** Draws and stores the thumbnail (the real one is `writeBoardThumbnail`). */
  write: () => Promise<unknown>;
  /** False for viewers, commenters and a read-only session: nothing is ever written. */
  canWrite: () => boolean;
  /** Called after a successful write (the lists refetch). */
  onWritten?: () => void;
  /** Called with a failure; it is never thrown. */
  onError?: (error: unknown) => void;
  now?: () => number;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface ThumbnailScheduler {
  /** An edit happened: (re)start the idle wait. */
  noteEdit(): void;
  /** The person is leaving the board: write now when something changed. */
  flush(): void;
  /** Stops the timer; later calls do nothing. */
  dispose(): void;
}

/**
 * After an editing session the thumbnail is written: 30 s after the last edit, and when the person
 * leaves, but at most once a minute and never while a write is running. Failures never reach the
 * UI. A write that is not allowed yet (rate limit) from the idle timer is retried when the minute
 * is over; one asked for on leaving is dropped (the next session writes it).
 */
export function createThumbnailScheduler(options: ThumbnailSchedulerOptions): ThumbnailScheduler {
  const now = options.now ?? Date.now;
  const setTimer = options.setTimer ?? ((run, ms) => setTimeout(run, ms));
  const clearTimer =
    options.clearTimer ??
    ((handle) => {
      clearTimeout(handle as ReturnType<typeof setTimeout>);
    });
  let dirty = false;
  let busy = false;
  let disposed = false;
  let lastWrite: number | null = null;
  let timer: unknown = null;

  const stopTimer = (): void => {
    if (timer !== null) {
      clearTimer(timer);
      timer = null;
    }
  };
  const wait = (): number =>
    lastWrite === null ? 0 : Math.max(0, lastWrite + THUMBNAIL_MIN_INTERVAL_MS - now());

  const attempt = (leaving: boolean): void => {
    if (disposed || !dirty || busy) return;
    if (!options.canWrite()) {
      dirty = false;
      return;
    }
    const remaining = wait();
    if (remaining > 0) {
      if (!leaving) {
        stopTimer();
        timer = setTimer(() => {
          timer = null;
          attempt(false);
        }, remaining);
      }
      return;
    }
    dirty = false;
    busy = true;
    lastWrite = now();
    options
      .write()
      .then(() => {
        options.onWritten?.();
      })
      .catch((error: unknown) => {
        options.onError?.(error);
      })
      .finally(() => {
        busy = false;
      });
  };

  return {
    noteEdit() {
      if (disposed) return;
      dirty = true;
      stopTimer();
      timer = setTimer(() => {
        timer = null;
        attempt(false);
      }, THUMBNAIL_IDLE_MS);
    },
    flush() {
      stopTimer();
      attempt(true);
    },
    dispose() {
      disposed = true;
      stopTimer();
    },
  };
}
