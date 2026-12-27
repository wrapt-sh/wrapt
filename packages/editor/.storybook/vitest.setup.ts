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
