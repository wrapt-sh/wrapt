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
// runner the default 1 s for `findBy*` and `waitFor` is not enough, which made stories flaky.
configure({ asyncUtilTimeout: 5000 });
