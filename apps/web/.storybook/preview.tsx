import type { Decorator, Preview } from '@storybook/react-vite';
import { useLayoutEffect } from 'react';
import { applyThemePreference } from '@wrapt/ui';
import '@wrapt/ui/styles.css';
import { installDefaultDataLayer } from '../src/test/default-layer';

type StoryTheme = 'light' | 'dark';

/**
 * Applies the theme in a layout effect keyed on the theme (not during render: render must stay
 * pure). Layout effects run before the first paint, so the first frame and the axe run see it.
 * It is a sibling rendered before the story, so its effect runs before the story's own layout
 * effects (a parent's effect would run after its children's).
 */
function ThemeEffect({ theme }: { theme: StoryTheme }) {
  useLayoutEffect(() => {
    // Storybook never writes the app's stored preference (persist: false).
    applyThemePreference(theme, { persist: false });
  }, [theme]);
  return null;
}

const withTheme: Decorator = (Story, context) => (
  <>
    <ThemeEffect theme={context.globals['theme'] as StoryTheme} />
    <Story />
  </>
);

/** Stories of presentation components that patch through the SDK need a data layer; none installed is replaced by a bare one. */
const withDataLayer: Decorator = (Story) => {
  installDefaultDataLayer();
  return <Story />;
};

const preview: Preview = {
  initialGlobals: { theme: 'light' },
  globalTypes: {
    theme: {
      description: 'Colour theme',
      toolbar: {
        title: 'Theme',
        icon: 'circlehollow',
        items: [
          { value: 'light', title: 'Light' },
          { value: 'dark', title: 'Dark' },
        ],
        dynamicTitle: true,
      },
    },
  },
  decorators: [withDataLayer, withTheme],
  parameters: {
    layout: 'fullscreen',
    a11y: {
      // Every violation fails, not only critical and serious (plan 4.7 "The stricter gate").
      test: 'error',
      // The whole document, so portaled popups (Base UI renders them under <body>) are audited.
      // Base UI's focus-trap sentinels (visually hidden, aria-hidden, tabindex 0, rendered around
      // every non-modal popup) are the one thing excluded: axe flags them as aria-hidden-focus.
      context: { include: 'body', exclude: ['[data-base-ui-focus-guard]'] },
    },
  },
};

export default preview;
