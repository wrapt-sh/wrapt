import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { CodeDiff } from './code-diff';

const PATCH = `diff --git a/src/greeting.ts b/src/greeting.ts
index 1111111..2222222 100644
--- a/src/greeting.ts
+++ b/src/greeting.ts
@@ -1,8 +1,9 @@
 import { name } from './name';
 
-export function greet(user: string): string {
-  return 'Hello, ' + user;
+export function greet(user: string, loud = false): string {
+  const text = \`Hello, \${user}\`;
+  return loud ? text.toUpperCase() : text;
 }
 
 // Unchanged helper.
 export const DEFAULT_NAME = name('example');
@@ -30,4 +31,5 @@
 export function farewell(user: string): string {
-  return 'Bye, ' + user;
+  const count = 3;
+  return \`Bye, \${user} (\${String(count)})\`;
 }
`;

/** A generated patch of added lines, for the collapse rule and the large-diff story. */
function generated(changed: number): string {
  const lines = Array.from(
    { length: changed },
    (_, i) => `+export const value${String(i)} = ${String(i)};`,
  );
  return `--- a/src/generated.ts\n+++ b/src/generated.ts\n@@ -0,0 +1,${String(changed)} @@\n${lines.join('\n')}\n`;
}

const meta = {
  title: 'Components/CodeDiff',
  component: CodeDiff,
  decorators: [
    (Story) => (
      <div className="max-w-5xl bg-bg p-5">
        <Story />
      </div>
    ),
  ],
  args: { patch: PATCH, path: 'src/greeting.ts' },
} satisfies Meta<typeof CodeDiff>;
export default meta;
type Story = StoryObj<typeof meta>;

/** Resolves once the highlighter has drawn the lines inside the shadow root. */
async function shadowText(canvasElement: HTMLElement): Promise<string> {
  let text = '';
  await waitFor(
    async () => {
      const host = canvasElement.querySelector('diffs-container');
      text = host?.shadowRoot?.textContent ?? '';
      await expect(text).toContain('greet');
    },
    { timeout: 10000 },
  );
  return text;
}

export const Stacked: Story = {
  play: async ({ canvasElement }) => {
    const region = within(canvasElement).getByRole('region', {
      name: 'Changes in src/greeting.ts',
    });
    const header = within(region).getByRole('button', { name: /src\/greeting\.ts/ });
    await expect(header).toHaveAttribute('aria-expanded', 'true');
    await expect(header).toHaveTextContent('+5');
    await shadowText(canvasElement);
    await userEvent.click(header);
    await expect(header).toHaveAttribute('aria-expanded', 'false');
  },
};

export const Split: Story = {
  args: { defaultLayout: 'split' },
  parameters: { viewport: { defaultViewport: 'desktop' } },
  play: async ({ canvasElement }) => {
    await shadowText(canvasElement);
    await expect(within(canvasElement).getByRole('button', { name: 'Split' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  },
};

/** The `+` and `-` markers are drawn as text before each changed line, not colour alone. */
export const Markers: Story = {
  play: async ({ canvasElement }) => {
    await shadowText(canvasElement);
    const root = canvasElement.querySelector('diffs-container')?.shadowRoot;
    const marker = (type: string): string | undefined => {
      const line = root?.querySelector(`[data-line][data-line-type="${type}"]`);
      return line ? getComputedStyle(line, '::before').content : undefined;
    };
    await expect(marker('change-addition')).toBe('"+"');
    await expect(marker('change-deletion')).toBe('"-"');
  },
};

/** Above 3,000 changed lines the diff waits for the button. */
export const CollapsedLargeDiff: Story = {
  args: { patch: generated(3001), path: 'src/generated.ts' },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('3,001 changed lines')).toBeVisible();
    await expect(canvasElement.querySelector('diffs-container')).toBeNull();
    await userEvent.click(canvas.getByRole('button', { name: 'Load diff' }));
    await waitFor(() => expect(canvasElement.querySelector('diffs-container')).not.toBeNull());
  },
};

/** A 5,000-line patch (ADR-0027). It has no timing assertion; open it to judge scrolling by eye. */
export const FiveThousandLines: Story = {
  args: { patch: generated(5000), path: 'src/generated.ts' },
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Load diff' }));
    await waitFor(() => expect(canvasElement.querySelector('diffs-container')).not.toBeNull(), {
      timeout: 15000,
    });
  },
};
