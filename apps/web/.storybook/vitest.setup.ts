import { configure } from 'storybook/test';
import { setProjectAnnotations } from '@storybook/react-vite';
import * as a11yAddonAnnotations from '@storybook/addon-a11y/preview';
import preview from './preview';

/** The theme each story project runs in: `stories-light` or `stories-dark` (vitest.config.ts). */
declare const __STORY_THEME__: 'light' | 'dark';

setProjectAnnotations([
  a11yAddonAnnotations,
  preview,
  { initialGlobals: { theme: __STORY_THEME__ } },
]);

// Lazy popups (menu, help sheet, drawer, palette) load their chunk on first use; under a loaded
// runner the default 1 s for `findBy*` and `waitFor` is not enough, which made stories flaky. The
// first screen of a file loads the most and has taken more than 5 s, so the wait is the browser
// tests' (`src/test/setup.browser.ts`). A longer wait costs a passing story nothing.
configure({ asyncUtilTimeout: 15_000 });

// A popup fades in from a transparent first frame, and a story that looks at it right after the
// click can see that frame on a loaded runner. Stories start with the popup shown.
const popups = document.createElement('style');
popups.textContent = '[data-starting-style] { opacity: 1 !important; }';
document.head.append(popups);
