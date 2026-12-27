import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach, beforeEach } from 'vitest';
import type { DataLayer } from '@/data/layer';
import { installDefaultDataLayer, removeDefaultDataLayer } from './default-layer';

let defaultLayer: DataLayer | undefined;

beforeEach(() => {
  defaultLayer = installDefaultDataLayer();
});

afterEach(() => {
  cleanup();
  removeDefaultDataLayer(defaultLayer);
  defaultLayer = undefined;
});

// jsdom has no canvas; libraries probing getContext get null instead of a "not implemented" error.
HTMLCanvasElement.prototype.getContext = () => null;

// jsdom does not implement scrolling; scroll restoration calls it.
window.scrollTo = () => undefined;
// ...nor scrolling an element into view (the Meetings transcript centres the current line).
Element.prototype.scrollIntoView = () => undefined;

// jsdom stubs that Base UI popups need (same set as packages/ui's test setup).
class ResizeObserverStub {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}
globalThis.ResizeObserver = ResizeObserverStub;

window.matchMedia = (query: string): MediaQueryList =>
  ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    // The DOM type still declares the legacy listener pair, so the mock implements it.
    /* eslint-disable @typescript-eslint/no-deprecated */
    addListener: () => undefined,
    removeListener: () => undefined,
    /* eslint-enable @typescript-eslint/no-deprecated */
    dispatchEvent: () => false,
  }) as MediaQueryList;

Element.prototype.setPointerCapture = () => undefined;
Element.prototype.releasePointerCapture = () => undefined;
Element.prototype.hasPointerCapture = () => false;
