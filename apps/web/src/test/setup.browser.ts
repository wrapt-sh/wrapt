import '@wrapt/ui/styles.css';
import '@testing-library/jest-dom/vitest';
import { cleanup, configure } from '@testing-library/react';
import { afterEach } from 'vitest';

// Lazy popups (palette, drawer, menu, help sheet) load their chunk on first use; under a loaded
// runner the default 1 s for `findBy*` and `waitFor` is not enough. A runner with more cores runs
// more files at once, and the first screen of a file then takes up to 5 s or more. A longer wait
// costs nothing when a test passes.
configure({ asyncUtilTimeout: 15_000 });

// Real Chromium: no jsdom stubs. The design-system styles are loaded so computed styles are real.
afterEach(() => {
  cleanup();
  document.documentElement.removeAttribute('data-theme');
});
