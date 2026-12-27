import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, within } from 'storybook/test';
import { ROOT_TOKENS, tokensWithPrefix } from './tokens-data';

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      <h2 className="text-lg font-semibold">{title}</h2>
      {children}
    </section>
  );
}

function Name({ token }: { token: string }) {
  return (
    <span className="flex flex-col">
      <span className="font-mono text-sm text-fg">{token}</span>
      <span className="font-mono text-xs text-fg-2">{ROOT_TOKENS[token]}</span>
    </span>
  );
}

function MotionDemo() {
  const [moved, setMoved] = useState(false);
  return (
    <div className="flex items-center gap-4">
      <button
        type="button"
        className="h-control rounded-sm border border-line-2 bg-surface px-2.5 text-md"
        onClick={() => {
          setMoved((m) => !m);
        }}
      >
        Run --dur
      </button>
      <span className="relative h-6 w-48 rounded-sm bg-sunken">
        <span
          data-slot="motion-dot"
          className="absolute top-1 left-1 size-4 rounded-full bg-accent transition-transform duration-(--dur) ease-(--ease)"
          style={{ transform: moved ? 'translateX(168px)' : 'none' }}
        />
      </span>
    </div>
  );
}

const RAIL = ['--chrome', '--rail-on'];
const RADII = ['--r-xs', '--r-sm', '--r', '--r-lg'];
const SHADOWS = ['--shadow-sm', '--shadow', '--btn-shadow', '--ring-focus'];
const DENSITY = ['--control-h', '--control-h-sm', '--row-h', '--bar-h'];
const LAYERS = tokensWithPrefix('--z-');
const MOTION = ['--dur-fast', '--dur', '--ease'];

const meta = {
  title: 'Foundations/Tokens',
  parameters: { layout: 'padded' },
  render: () => (
    <div className="flex flex-col gap-6 bg-surface p-3 text-fg">
      <Section title="Radius">
        <div className="flex flex-wrap gap-4">
          {RADII.map((token) => (
            <div key={token} className="flex flex-col items-start gap-1.5" data-slot="radius">
              <span
                aria-hidden="true"
                className="size-14 border border-line-control bg-sunken"
                style={{ borderRadius: `var(${token})` }}
              />
              <Name token={token} />
            </div>
          ))}
        </div>
      </Section>
      <Section title="Module rail">
        <div className="flex flex-wrap gap-4 rounded-md border border-line bg-chrome p-4">
          {RAIL.map((token) => (
            <div key={token} className="flex flex-col items-start gap-1.5" data-slot="rail">
              <span
                aria-hidden="true"
                className="size-9 rounded-md border border-line"
                style={{ background: `var(${token})` }}
              />
              <Name token={token} />
            </div>
          ))}
        </div>
      </Section>
      <Section title="Shadow">
        <div className="flex flex-wrap gap-6 bg-chrome p-4">
          {SHADOWS.map((token) => (
            <div key={token} className="flex flex-col items-start gap-2" data-slot="shadow">
              <span
                aria-hidden="true"
                className="size-14 rounded-md bg-surface"
                style={{ boxShadow: `var(${token})` }}
              />
              <Name token={token} />
            </div>
          ))}
        </div>
      </Section>
      <Section title="Density">
        <div className="flex flex-col gap-2">
          {DENSITY.map((token) => (
            <div key={token} className="flex items-center gap-3" data-slot="density">
              <span
                aria-hidden="true"
                className="w-24 rounded-xs bg-accent-soft"
                style={{ height: `var(${token})` }}
              />
              <Name token={token} />
            </div>
          ))}
        </div>
      </Section>
      <Section title="Layers">
        <table className="w-full max-w-md border-collapse text-sm">
          <thead>
            <tr className="border-b border-line text-left text-2xs tracking-eyebrow text-fg-2 uppercase">
              <th scope="col" className="px-2 py-1.5 font-medium">
                Token
              </th>
              <th scope="col" className="px-2 py-1.5 font-medium">
                z-index
              </th>
            </tr>
          </thead>
          <tbody>
            {[...LAYERS]
              .sort((a, b) => Number(ROOT_TOKENS[a]) - Number(ROOT_TOKENS[b]))
              .map((token) => (
                <tr key={token} data-slot="layer" className="border-b border-line">
                  <td className="px-2 py-1 font-mono">{token}</td>
                  <td className="px-2 py-1 font-mono">{ROOT_TOKENS[token]}</td>
                </tr>
              ))}
          </tbody>
        </table>
      </Section>
      <Section title="Motion">
        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap gap-6">
            {MOTION.map((token) => (
              <Name key={token} token={token} />
            ))}
          </div>
          <p className="m-0 text-sm text-fg-2">
            Under prefers-reduced-motion the durations are 0 ms and animations are off.
          </p>
          <MotionDemo />
        </div>
      </Section>
    </div>
  ),
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

export const All: Story = {
  play: async ({ canvasElement }) => {
    await expect(canvasElement.querySelectorAll('[data-slot="radius"]')).toHaveLength(4);
    await expect(canvasElement.querySelectorAll('[data-slot="rail"]')).toHaveLength(2);
    await expect(canvasElement.querySelectorAll('[data-slot="shadow"]')).toHaveLength(4);
    await expect(canvasElement.querySelectorAll('[data-slot="density"]')).toHaveLength(4);
    await expect(canvasElement.querySelectorAll('[data-slot="layer"]')).toHaveLength(6);
    await expect(within(canvasElement).getByText('--z-toast')).toBeVisible();
  },
};
