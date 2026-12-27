/**
 * Loading of the palette chunk (plan 4.8). The dialog, the primitives and the providers are one
 * dynamic import, started when the browser is idle after the first render, on pointer-enter or
 * focus of the search button, or by the first open at the latest.
 */
type PaletteModule = typeof import('./Palette');

let loading: Promise<PaletteModule> | null = null;
let ready = false;

export function loadPalette(): Promise<PaletteModule> {
  loading ??= import('./Palette').then(
    (module) => {
      ready = true;
      return module;
    },
    (error: unknown) => {
      loading = null;
      throw error instanceof Error ? error : new Error('Could not load the command palette');
    },
  );
  return loading;
}

/**
 * Starts loading. A failure is forgotten here, so the next `loadPalette` imports again; the lazy
 * component the host renders is not: it caches the rejection until the frame's Reload swaps it
 * for a fresh one (`LazyBoundary`).
 */
export function preloadPalette(): void {
  loadPalette().catch(() => undefined);
}

/** The chunk has arrived: an open is warm, not cold. */
export function isPaletteReady(): boolean {
  return ready;
}

/** Whether anything asked for the chunk yet. */
export function wasPaletteRequested(): boolean {
  return loading !== null;
}

/** For tests: forget that the chunk was requested or loaded. */
export function resetPaletteLoader(): void {
  loading = null;
  ready = false;
}
