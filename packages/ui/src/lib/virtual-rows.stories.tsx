import type { Meta, StoryObj } from '@storybook/react-vite';
import { useRef } from 'react';
import { Button } from '../components/button';
import { useVirtualRows } from './virtual-rows';

function ThousandRows() {
  const scroll = useRef<HTMLDivElement>(null);
  const rows = useVirtualRows({
    count: 1000,
    getScrollElement: () => scroll.current,
    estimateSize: () => 40,
  });
  return (
    <div className="w-96 space-y-2">
      <div className="flex items-center justify-between text-sm text-fg-2">
        <span>1,000 comments · {rows.items.length} rendered</span>
        <Button
          size="sm"
          onClick={() => {
            rows.scrollToIndex(999);
          }}
        >
          Latest
        </Button>
      </div>
      {/* eslint-disable jsx-a11y/no-noninteractive-tabindex -- Keyboard users need to focus this text-only scroll region. */}
      <div
        ref={scroll}
        role="region"
        aria-label="Example comments"
        tabIndex={0}
        className="h-80 overflow-auto rounded-sm border border-line bg-surface"
      >
        <div
          role="list"
          aria-label="Comments"
          style={{ height: rows.totalSize, position: 'relative' }}
        >
          {rows.items.map((item) => (
            <div
              key={item.key}
              role="listitem"
              aria-setsize={1000}
              aria-posinset={item.index + 1}
              data-index={item.index}
              className="flex w-full items-center border-b border-line px-3 text-md text-fg"
              style={{ position: 'absolute', top: item.start, height: item.size }}
            >
              Comment {item.index + 1} · Review update
            </div>
          ))}
        </div>
      </div>
      {/* eslint-enable jsx-a11y/no-noninteractive-tabindex */}
    </div>
  );
}

const meta = { title: 'Patterns/Virtual rows', component: ThousandRows } satisfies Meta<
  typeof ThousandRows
>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Thousand: Story = {};
