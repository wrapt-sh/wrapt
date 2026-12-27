import type { StorybookConfig } from '@storybook/react-vite';
import { dropStorybookPlugins } from './vite-plugins.ts';

const config: StorybookConfig = {
  framework: '@storybook/react-vite',
  stories: ['../src/**/*.stories.tsx'],
  addons: ['@storybook/addon-a11y', '@storybook/addon-vitest'],
  core: { disableTelemetry: true },
  viteFinal(viteConfig) {
    // Tailwind, React and the `@` alias come from vite.config.ts, which Storybook loads.
    viteConfig.plugins = dropStorybookPlugins(viteConfig.plugins);
    return viteConfig;
  },
};

export default config;
