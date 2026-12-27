import '@wrapt/ui/styles.css';
import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach } from 'vitest';

// Real Chromium: no jsdom stubs. The design-system styles are loaded so computed styles are real.
afterEach(() => {
  cleanup();
});
