import type { Meta, StoryObj } from '@storybook/react-vite';
import { useLayoutEffect, useRef, useState } from 'react';
import { expect } from 'storybook/test';
import { ROOT_TOKENS, tokensWithPrefix } from './tokens-data';

const SCALE = tokensWithPrefix('--fs-');

function Row({ token }: { token: string }) {
  const ref = useRef<HTMLParagraphElement>(null);
  const [measured, setMeasured] = useState('');
  const theme = document.documentElement.getAttribute('data-theme');
  useLayoutEffect(() => {
    if (!ref.current) return;
    const style = getComputedStyle(ref.current);
    const family = style.fontFamily.split(',')[0]?.replaceAll('"', '').trim() ?? '';
    setMeasured(`${family} / ${style.fontSize} / ${style.lineHeight}`);
  }, [token, theme]);
  return (
    <tr data-slot="type-row" className="border-b border-line">
      <th scope="row" className="px-2 py-2 text-left font-mono text-sm font-normal text-fg-2">
        {token}
      </th>
      <td className="px-2 py-2 font-mono text-sm text-fg-2">{ROOT_TOKENS[token]}</td>
      <td className="px-2 py-2 font-mono text-sm text-fg-2" data-slot="type-measured">
        {measured}
      </td>
      <td className="px-2 py-2">
        <p ref={ref} className="m-0" style={{ fontSize: `var(${token})` }}>
          Agents reach company data only through the gateway.
        </p>
      </td>
    </tr>
  );
}

const meta = {
  title: 'Foundations/Typography',
  parameters: { layout: 'padded' },
  render: () => (
    <div className="flex flex-col gap-4 bg-surface p-3 text-fg">
      <section className="flex flex-col gap-1">
        <h2 className="text-lg font-semibold">Families</h2>
        <p className="m-0 font-sans text-base">
          Sans: <span className="font-mono text-sm text-fg-2">{ROOT_TOKENS['--font']}</span>
        </p>
        <p className="m-0 font-mono text-base">
          Mono: <span className="text-sm text-fg-2">{ROOT_TOKENS['--mono']}</span>
        </p>
        <p className="m-0 text-sm text-fg-2">
          Line height {ROOT_TOKENS['--lh']}; letter spacing body {ROOT_TOKENS['--ls-body']}, heading{' '}
          {ROOT_TOKENS['--ls-heading']}, eyebrow {ROOT_TOKENS['--ls-eyebrow']}.
        </p>
      </section>
      <table className="w-full max-w-4xl border-collapse text-sm">
        <caption className="pb-2 text-left text-lg font-semibold">Type scale</caption>
        <thead>
          <tr className="border-b border-line text-left text-2xs tracking-eyebrow text-fg-2 uppercase">
            <th scope="col" className="px-2 py-1.5 font-medium">
              Token
            </th>
            <th scope="col" className="px-2 py-1.5 font-medium">
              Declared
            </th>
            <th scope="col" className="px-2 py-1.5 font-medium">
              Family / size / line height
            </th>
            <th scope="col" className="px-2 py-1.5 font-medium">
              Sample
            </th>
          </tr>
        </thead>
        <tbody>
          {SCALE.map((token) => (
            <Row key={token} token={token} />
          ))}
        </tbody>
      </table>
    </div>
  ),
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

export const Scale: Story = {
  play: async ({ canvasElement }) => {
    await expect(SCALE).toHaveLength(8);
    const rows = canvasElement.querySelectorAll('[data-slot="type-row"]');
    await expect(rows).toHaveLength(SCALE.length);
    const first = canvasElement.querySelector('[data-slot="type-measured"]');
    await expect(first?.textContent).toMatch(/\/ 11px \//);
  },
};
