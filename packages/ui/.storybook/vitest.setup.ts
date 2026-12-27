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

// A popup fades in from a transparent first frame, and a story that looks at it right after the
// click can see that frame on a loaded runner. Stories start with the popup shown.
const popups = document.createElement('style');
popups.textContent = '[data-starting-style] { opacity: 1 !important; }';
document.head.append(popups);
