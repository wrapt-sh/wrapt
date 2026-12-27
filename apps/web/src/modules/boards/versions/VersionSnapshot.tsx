import type { BoardItem, Ctx2D } from '@wrapt/board-engine';
import { QueryObserver, useQueryClient } from '@tanstack/react-query';
import { useEffect, useMemo, useRef, useState } from 'react';
import { entityQuery } from '@/shell/sdk';
import { cardRef } from '../canvas/cards/card-display';
import { browserImage } from '../canvas/export-png';
import { useCardFaceVersion } from '../canvas/cards/use-card-faces';
import { cardFaceResolver } from '../canvas/find/card-face';
import { useCanvasTheme } from '../canvas/theme';
import { loadSnapshotImages, paintSnapshot, snapshotBounds, snapshotSize } from './snapshot';

const MAX_WIDTH = 300;
const MAX_HEIGHT = 200;

/**
 * Watches the entity of every Wrapt card of the version, so the viewer's own permission decides
 * what the card shows (the resolver reads the query cache); the board's own cards are watched by
 * the board, a card only a past version has is watched here.
 */
export function useCardEntities(items: readonly BoardItem[]): void {
  const queryClient = useQueryClient();
  const refs = Array.from(new Set(items.filter((item) => item.t === 'ref_card').map(cardRef)))
    .filter((ref) => ref !== '')
    .sort()
    .join('\n');
  useEffect(() => {
    const offs: (() => void)[] = [];
    for (const ref of refs === '' ? [] : refs.split('\n')) {
      const options = entityQuery(ref);
      const queryKey = options?.queryKey;
      if (options === undefined || queryKey === undefined) continue;
      const observer = new QueryObserver(queryClient, { ...options, queryKey, staleTime: 30_000 });
      offs.push(observer.subscribe(() => undefined));
    }
    return () => {
      for (const off of offs) off();
    };
  }, [queryClient, refs]);
}

/** A read-only picture of a version's items on a canvas, fit to the content, theme aware. */
export function VersionSnapshot({ items, title }: { items: readonly BoardItem[]; title: string }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const theme = useCanvasTheme();
  const faces = useCardFaceVersion();
  useCardEntities(items);
  const bounds = useMemo(() => snapshotBounds(items), [items]);
  // The pictures of the version's image items, loaded with the board's authorized loader; the
  // snapshot is painted again when they arrive.
  const [images, setImages] = useState<ReadonlyMap<string, unknown>>(() => new Map());
  useEffect(() => {
    let current = true;
    void loadSnapshotImages(items, browserImage).then((loaded) => {
      if (current) setImages(loaded);
    });
    return () => {
      current = false;
    };
  }, [items]);

  useEffect(() => {
    const element = canvas.current;
    if (element === null || bounds === undefined) return;
    const ratio = Math.min(2, window.devicePixelRatio || 1);
    const size = snapshotSize(bounds, MAX_WIDTH, MAX_HEIGHT, ratio);
    element.width = size.width;
    element.height = size.height;
    element.style.width = `${String(size.width / ratio)}px`;
    element.style.height = `${String(size.height / ratio)}px`;
    const ctx = element.getContext('2d');
    if (!ctx) return;
    paintSnapshot(
      ctx as unknown as Ctx2D,
      items,
      { maxWidth: MAX_WIDTH, maxHeight: MAX_HEIGHT, ratio },
      theme,
      cardFaceResolver,
      (file) => images.get(file),
    );
    // `faces` changes when an entity the cards show changes; `images` when the pictures arrive.
  }, [items, bounds, theme, faces, images]);

  if (bounds === undefined) {
    return <p className="text-fg-3">This version was empty.</p>;
  }
  return (
    <canvas
      ref={canvas}
      data-slot="version-snapshot"
      role="img"
      aria-label={`Snapshot of ${title}`}
      className="max-w-full self-center rounded border border-line"
    />
  );
}
