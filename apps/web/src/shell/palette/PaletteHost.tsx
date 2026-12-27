import { Suspense, useEffect, useRef } from 'react';
import { createRetryableLazy, LazyBoundary } from '../frame/LazyBoundary';
import { endColdOpen } from './cold-open';
import { loadPalette, preloadPalette } from './preload';
import { usePaletteStore } from './store';

// The dialog, the primitives and the providers: one chunk, loaded when idle or on intent.
const Palette = createRetryableLazy(loadPalette);

/** The idle callback, or a 2 s timer where there is none (Safari). Returns the cancel function. */
export function whenIdle(callback: () => void): () => void {
  if (typeof window.requestIdleCallback === 'function') {
    const handle = window.requestIdleCallback(callback);
    return () => {
      window.cancelIdleCallback(handle);
    };
  }
  const timer = setTimeout(callback, 2000);
  return () => {
    clearTimeout(timer);
  };
}

/**
 * Mounted once in the app frame. Preloads the palette chunk when the browser is idle, mounts the
 * palette while `open` is true, and gives focus back when it closes: to the element that opened
 * it, or to the view's `h1` when that element is gone (SHL-FR-10). Nothing of the palette is in
 * the initial chunk but this file, the store and the loader.
 */
export function PaletteHost() {
  const open = usePaletteStore((s) => s.open);
  const closePalette = usePaletteStore((s) => s.closePalette);

  useEffect(() => whenIdle(preloadPalette), []);

  const wasOpen = useRef(false);
  useEffect(() => {
    if (open) {
      wasOpen.current = true;
      return;
    }
    endColdOpen();
    if (!wasOpen.current) return;
    wasOpen.current = false;
    const { invoker } = usePaletteStore.getState();
    // Let the dialog's own focus return and any route change settle first; only a focus that
    // landed nowhere (on the body) is moved.
    const frame = requestAnimationFrame(() => {
      const active = document.activeElement;
      if (active && active !== document.body) return;
      const target = invoker?.isConnected
        ? invoker
        : document.querySelector<HTMLElement>('[data-view-heading]');
      target?.focus();
    });
    return () => {
      cancelAnimationFrame(frame);
    };
  }, [open]);

  if (!open) return null;
  return (
    // A palette that never mounted (failed chunk, render error) must not leave the cold-open key
    // capture on: it would swallow typing everywhere while the notice shows.
    <LazyBoundary floating onReload={Palette.reset} onError={endColdOpen}>
      <Suspense fallback={null}>
        <Palette onClose={closePalette} />
      </Suspense>
    </LazyBoundary>
  );
}
