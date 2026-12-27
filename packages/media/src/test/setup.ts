import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach } from 'vitest';

afterEach(cleanup);
Object.defineProperty(document, 'fonts', {
  configurable: true,
  value: { ready: Promise.resolve() },
});

window.matchMedia = (query: string): MediaQueryList => ({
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
});
Element.prototype.setPointerCapture = () => undefined;
Element.prototype.releasePointerCapture = () => undefined;
Element.prototype.hasPointerCapture = () => false;
