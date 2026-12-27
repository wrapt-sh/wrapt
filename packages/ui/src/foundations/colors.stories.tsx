import type { Meta, StoryObj } from '@storybook/react-vite';
import { useLayoutEffect, useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { applyThemePreference } from '../theme';
import { ColorSwatches } from './color-swatches';
import { COLOR_TOKENS } from './tokens-data';

const meta = {
  title: 'Foundations/Colors',
  parameters: { layout: 'padded' },
  render: (_args, context) => <ColorSwatches theme={context.globals['theme'] as string} />,
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

/** Every colour token has a swatch with its name and the value the browser computes. */
export const All: Story = {
  play: async ({ canvasElement }) => {
    const swatches = canvasElement.querySelectorAll('[data-slot="swatch"]');
    await expect(swatches).toHaveLength(COLOR_TOKENS.length);
    await expect(COLOR_TOKENS).toContain('--fg-3');
    await expect(COLOR_TOKENS).toContain('--ansi-bright-white');
    await expect(within(canvasElement).getByText('--accent')).toBeVisible();
    await waitFor(async () => {
      for (const value of canvasElement.querySelectorAll('[data-slot="swatch-value"]')) {
        await expect(value.textContent).toMatch(/^(rgb|oklab|oklch|color)/);
      }
    });
  },
};

/** Switches the theme the way the Storybook decorator does: the apply effect comes before the swatches. */
function ApplyTheme({ theme }: { theme: string }) {
  useLayoutEffect(() => {
    applyThemePreference(theme === 'dark' ? 'dark' : 'light', { persist: false });
  }, [theme]);
  return null;
}

function ThemeSwitcher() {
  const [theme, setTheme] = useState(
    document.documentElement.getAttribute('data-theme') ?? 'light',
  );
  return (
    <>
      <ApplyTheme theme={theme} />
      <button
        type="button"
        onClick={() => {
          setTheme(theme === 'dark' ? 'light' : 'dark');
        }}
      >
        Switch theme
      </button>
      <ColorSwatches theme={theme} />
    </>
  );
}

/** The computed `background-color` a token resolves to in the current theme. */
function computedBackground(token: string): string {
  const probe = document.createElement('span');
  probe.style.backgroundColor = `var(${token})`;
  document.body.append(probe);
  const value = getComputedStyle(probe).backgroundColor;
  probe.remove();
  return value;
}

/** After a theme switch the swatch values are those of the new theme, not the previous one. */
export const ThemeSwitch: Story = {
  render: () => <ThemeSwitcher />,
  play: async ({ canvasElement }) => {
    const shown = () =>
      canvasElement.querySelector('[data-token="--bg"] [data-slot="swatch-value"]')?.textContent;
    await waitFor(async () => {
      await expect(shown()).toBe(computedBackground('--bg'));
    });
    const before = shown();
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Switch theme' }));
    await waitFor(async () => {
      await expect(shown()).not.toBe(before);
      await expect(shown()).toBe(computedBackground('--bg'));
    });
  },
};
