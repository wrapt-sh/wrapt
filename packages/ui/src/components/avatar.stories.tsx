import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect } from 'storybook/test';
import { AgentMark } from '../glyphs/agent-mark';
import { Avatar } from './avatar';

const meta = {
  title: 'Components/Avatar',
  component: Avatar,
  args: { name: 'Maya Lind' },
} satisfies Meta<typeof Avatar>;
export default meta;
type Story = StoryObj<typeof meta>;

/** Both sizes and Unicode names, audited in the light and dark story projects. */
export const States: Story = {
  render: () => (
    <div className="flex flex-col gap-4 bg-surface p-4 text-fg">
      {(['sm', 'lg'] as const).map((size) => (
        <div key={size} className="flex flex-wrap gap-5">
          {[
            'Maya Lind',
            'Tom Becker',
            'Ines Moreau',
            'Omar Haddad',
            'Lena Vogel',
            'José Álvarez',
            'Gwen Hart',
            'Bea Stone',
          ].map((name) => (
            <div key={name} className="flex items-center gap-2 text-md">
              <Avatar name={name} seed={name} size={size} title={name} />
              <span>{name}</span>
            </div>
          ))}
        </div>
      ))}
    </div>
  ),
  play: async ({ canvasElement }) => {
    const avatars = canvasElement.querySelectorAll('[data-avatar]');
    await expect(avatars).toHaveLength(16);
    for (const [index, avatar] of [...avatars].entries()) {
      await expect(avatar).toHaveAttribute('aria-hidden', 'true');
      await expect(avatar).toHaveAttribute('title', avatar.nextElementSibling?.textContent);
      const style = getComputedStyle(avatar);
      await expect(style.width).toBe(index < 8 ? '20px' : '26px');
      await expect(style.height).toBe(style.width);
      await expect(style.fontSize).toBe(index < 8 ? '8.5px' : '10px');
      await expect(style.fontWeight).toBe('600');
      await expect(Number.parseFloat(style.letterSpacing)).toBeCloseTo(
        Number.parseFloat(style.fontSize) * 0.02,
      );
      // Flex rows blockify inline-grid, just as the mockup's avatar rows do.
      await expect(style.display).toBe('grid');
      await expect(style.placeItems).toBe('center');
      await expect(style.flexShrink).toBe('0');
      await expect(Number.parseFloat(style.borderRadius)).toBeGreaterThanOrEqual(
        Number.parseFloat(style.width) / 2,
      );
    }
  },
};

/** A thread chat's person beside a Codex mark: the same 18 px rounded square. */
export const Square: Story = {
  render: () => (
    <div className="flex flex-col gap-3 bg-surface p-4 text-fg">
      {['Maya Lind', 'Omar Haddad'].map((name) => (
        <div key={name} className="flex items-start gap-2.5 text-md">
          <Avatar
            name={name}
            seed={name}
            shape="square"
            title={name}
            className="mt-0.5 size-4.5 text-[8px]"
          />
          <span>{name}</span>
        </div>
      ))}
      <div className="flex items-start gap-2.5 text-md">
        <AgentMark agent="codex" label="Codex" size="sm" className="mt-0.5" />
        <span>Codex</span>
      </div>
    </div>
  ),
  play: async ({ canvasElement }) => {
    const mark = canvasElement.querySelector('[data-slot="agent-mark"]');
    if (!mark) throw new Error('Agent mark was not rendered');
    const markBox = mark.getBoundingClientRect();
    const avatars = canvasElement.querySelectorAll('[data-avatar]');
    await expect(avatars).toHaveLength(2);
    for (const avatar of avatars) {
      const style = getComputedStyle(avatar);
      const box = avatar.getBoundingClientRect();
      await expect([box.width, box.height]).toEqual([markBox.width, markBox.height]);
      await expect(box.left).toBe(markBox.left);
      await expect(style.marginTop).toBe(getComputedStyle(mark).marginTop);
      await expect(style.borderRadius).toBe('4px');
      await expect(style.fontSize).toBe('8px');
      await expect(avatar.nextElementSibling?.getBoundingClientRect().left).toBe(
        mark.nextElementSibling?.getBoundingClientRect().left,
      );
    }
  },
};
