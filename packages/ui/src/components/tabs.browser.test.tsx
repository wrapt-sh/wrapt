import { render } from '@testing-library/react';
import { afterAll, describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import { Tabs, TabsList, TabsTab } from './tabs';

const MANY = [
  'Overview',
  'Comments',
  'Activity',
  'Subtasks',
  'Linked notes',
  'Meetings',
  'History',
];

function renderStrip() {
  const view = render(
    <Tabs defaultValue="overview" style={{ width: 300 }}>
      <TabsList aria-label="Task sections">
        {MANY.map((name) => (
          <TabsTab key={name} value={name.toLowerCase()}>
            {name}
          </TabsTab>
        ))}
      </TabsList>
    </Tabs>,
  );
  const list = view.getByRole('tablist');
  return { list, view };
}

afterAll(async () => {
  await page.viewport(414, 896);
});

/** The strip is 300 px wide at every viewport width, so it always overflows; only the media query varies. */
describe('Tabs scrollbar at real viewport widths (PRD-00 6.3)', () => {
  it.each([
    [390, true],
    [599, true],
    [600, false],
    [1024, false],
  ])('at %i px the scrollbar is hidden: %s', async (width, hidden) => {
    await page.viewport(width, 800);
    expect(window.innerWidth).toBe(width);
    const { list } = renderStrip();
    // The strip really overflows, so a visible scrollbar would be a real one.
    expect(list.scrollWidth).toBeGreaterThan(list.clientWidth);
    const style = getComputedStyle(list);
    expect(style.overflowX).toBe('auto');
    expect(style.scrollbarWidth === 'none').toBe(hidden);
    expect(getComputedStyle(list, '::-webkit-scrollbar').display === 'none').toBe(hidden);
  });
});
