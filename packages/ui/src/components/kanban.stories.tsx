import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { Kanban, type KanbanColumn, type KanbanMove } from './kanban';
import { MenuItem } from './menu';

interface Item {
  id: string;
  title: string;
}
const seed: KanbanColumn<Item>[] = [
  {
    id: 'todo',
    label: 'To do',
    items: [
      { id: 'T-205', title: 'Prepare the demo' },
      { id: 'T-206', title: 'Update the guide' },
      { id: 'T-207', title: 'Check the preview' },
    ],
  },
  {
    id: 'review',
    label: 'In review',
    items: [
      { id: 'T-208', title: 'Review onboarding' },
      { id: 'T-209', title: 'Review the report' },
    ],
  },
  { id: 'done', label: 'Done', items: [] },
];
function Demo({ reorder = true }: { reorder?: boolean }) {
  const [columns, setColumns] = useState(seed);
  const [last, setLast] = useState<KanbanMove | null>(null);
  function move(payload: KanbanMove) {
    setLast(payload);
    setColumns((current) => {
      const item = current.flatMap((c) => c.items).find((i) => i.id === payload.itemId);
      if (!item) return current;
      return current.map((c) => {
        const items = c.items.filter((i) => i.id !== item.id);
        if (c.id === payload.to) {
          const before = items.findIndex((i) => i.id === payload.beforeId);
          const after = items.findIndex((i) => i.id === payload.afterId);
          items.splice(before >= 0 ? before : after >= 0 ? after + 1 : 0, 0, item);
        }
        return { ...c, items };
      });
    });
  }
  return (
    <div className="w-[960px]">
      <Kanban
        columns={columns}
        canReorder={() => reorder}
        onMove={move}
        itemLabel={(id) => id}
        columnLabel={(id) => seed.find((c) => c.id === id)?.label ?? id}
        renderItem={(item) => (
          <button
            type="button"
            className="flex min-h-12 w-full flex-col items-start gap-1 text-left"
          >
            <span className="text-xs text-fg-2">{item.id}</span>
            <span>{item.title}</span>
          </button>
        )}
        renderItemMenu={() => <MenuItem>Open</MenuItem>}
        renderColumnFooter={(column) => (
          <button type="button" className="text-fg-2">
            Add to {column.label}
          </button>
        )}
      />
      <output data-testid="last-move" className="sr-only">
        {JSON.stringify(last)}
      </output>
    </div>
  );
}
const meta = { title: 'Components/Kanban', render: () => <Demo /> } satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;
const live = () => document.querySelector('[aria-live="assertive"]');
const card = (id: string) => {
  const element = document.querySelector<HTMLElement>(`[data-kanban-item="${id}"]`);
  if (!element) throw new Error('Missing story card');
  return element;
};

export const Keyboard: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const body = within(document.body);
    const source = within(card('T-205')).getByRole('button', { name: /Prepare the demo/ });
    const trigger = canvas.getByRole('button', { name: 'Actions for T-205' });
    await expect(canvas.queryByRole('button', { name: 'Move T-205' })).toBeNull();
    await expect(getComputedStyle(trigger).opacity).toBe('0');
    source.focus();
    await expect(getComputedStyle(trigger).opacity).toBe('1');
    await userEvent.keyboard('{Shift>}{F10}{/Shift}');
    await waitFor(() => expect(body.getByRole('menuitem', { name: 'Open' })).toBeVisible());
    await userEvent.click(body.getByRole('menuitem', { name: 'Move down' }));
    await waitFor(() =>
      expect(canvas.getByTestId('last-move')).toHaveTextContent('"afterId":"T-206"'),
    );
    within(card('T-205'))
      .getByRole('button', { name: /Prepare the demo/ })
      .focus();
    await userEvent.keyboard('{ContextMenu}');
    await userEvent.click(await body.findByRole('menuitem', { name: 'Move to ▸ In review' }));
    await expect(
      within(canvas.getByRole('region', { name: 'In review' })).getByText('Prepare the demo'),
    ).toBeVisible();
  },
};

export const Cancel: Story = {
  play: async ({ canvasElement }) => {
    const user = userEvent.setup();
    const source = within(card('T-205')).getByRole('button', { name: /Prepare the demo/ });
    const rect = source.getBoundingClientRect();
    await user.pointer({
      target: source,
      keys: '[MouseLeft>]',
      coords: { clientX: rect.left + 20, clientY: rect.top + 10 },
    });
    await user.pointer({
      target: source,
      coords: { clientX: rect.left + 30, clientY: rect.top + 10 },
    });
    await waitFor(() => expect(live()).toHaveTextContent('Picked up T-205'));
    await user.keyboard('{Escape}');
    await waitFor(() => expect(live()).toHaveTextContent('Moving T-205 was cancelled'));
    await user.pointer({ keys: '[/MouseLeft]' });
    await expect(within(canvasElement).getByTestId('last-move')).toHaveTextContent('null');
  },
};

export const PointerReorder: Story = {
  play: async ({ canvasElement }) => {
    const user = userEvent.setup();
    const source = within(card('T-205')).getByRole('button', { name: /Prepare the demo/ });
    const target = card('T-206');
    const a = source.getBoundingClientRect();
    const b = target.getBoundingClientRect();
    await user.pointer({
      target: source,
      keys: '[MouseLeft>]',
      coords: { clientX: a.left + 20, clientY: a.top + 10 },
    });
    await user.pointer({ target: source, coords: { clientX: a.left + 30, clientY: a.top + 10 } });
    await waitFor(() => expect(live()).toHaveTextContent('Picked up T-205'));
    await user.pointer({
      target,
      coords: { clientX: b.left + b.width / 2, clientY: b.top + b.height / 2 },
    });
    await waitFor(() => expect(live()).toHaveTextContent('T-205 is over To do, position 2 of 3'));
    await user.pointer({
      target,
      keys: '[/MouseLeft]',
      coords: { clientX: b.left + b.width / 2, clientY: b.top + b.height / 2 },
    });
    await waitFor(() => expect(live()).toHaveTextContent('Moved T-205 to To do'));
    await expect(within(canvasElement).getByTestId('last-move')).toHaveTextContent(
      '"afterId":"T-206"',
    );
  },
};

export const Pointer: Story = {
  play: async ({ canvasElement }) => {
    const user = userEvent.setup();
    const source = within(card('T-205')).getByRole('button', { name: /Prepare the demo/ });
    const target = within(canvasElement).getByRole('region', { name: 'Done' });
    const a = source.getBoundingClientRect();
    const b = target.getBoundingClientRect();
    // The card's own surface activates after 4 px; no drag handle is involved.
    const x = a.left + a.width / 2;
    const y = a.top + a.height / 2;
    await user.pointer({
      target: source,
      keys: '[MouseLeft>]',
      coords: { clientX: x, clientY: y },
    });
    await user.pointer({ target: source, coords: { clientX: x + 2, clientY: y } });
    await expect(live()).not.toHaveTextContent('Picked up');
    await user.pointer({ target: source, coords: { clientX: x + 8, clientY: y } });
    await waitFor(() => expect(live()).toHaveTextContent('Picked up T-205'));
    await user.pointer({
      target,
      coords: { clientX: b.left + b.width / 2, clientY: b.top + 70 },
    });
    await waitFor(() => expect(live()).toHaveTextContent('is over Done'));
    await user.pointer({
      target,
      keys: '[/MouseLeft]',
      coords: { clientX: b.left + b.width / 2, clientY: b.top + 70 },
    });
    await waitFor(() => expect(live()).toHaveTextContent('Moved T-205 to Done'));
  },
};

export const MenuAlternative: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const body = within(document.body);
    await userEvent.pointer({ target: card('T-205'), keys: '[MouseRight]' });
    await userEvent.click(await body.findByRole('menuitem', { name: 'Move down' }));
    await waitFor(() =>
      expect(canvas.getByTestId('last-move')).toHaveTextContent('"afterId":"T-206"'),
    );
    // A closing menu stays in the DOM during its exit; never pick an item from it.
    await waitFor(() => expect(body.queryByRole('menu')).toBeNull());
    await userEvent.click(canvas.getByRole('button', { name: 'Actions for T-205' }));
    await userEvent.click(await body.findByRole('menuitem', { name: 'Move up' }));
    await waitFor(() =>
      expect(canvas.getByTestId('last-move')).toHaveTextContent('"beforeId":"T-206"'),
    );
    await waitFor(() => expect(body.queryByRole('menu')).toBeNull());
    await userEvent.click(canvas.getByRole('button', { name: 'Actions for T-205' }));
    await userEvent.click(await body.findByRole('menuitem', { name: 'Move to ▸ In review' }));
    await expect(
      within(canvas.getByRole('region', { name: 'In review' })).getByText('Prepare the demo'),
    ).toBeVisible();
    await waitFor(() => expect(body.queryByRole('menu')).toBeNull());
    // End open so axe checks the portaled menu too.
    await userEvent.click(canvas.getByRole('button', { name: 'Actions for T-205' }));
    const menu = await body.findByRole('menu');
    await waitFor(() => expect(menu).toBeVisible());
  },
};

export const StatusOrder: Story = {
  render: () => <Demo reorder={false} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: 'Actions for T-205' }));
    const body = within(document.body);
    await expect(body.queryByRole('menuitem', { name: 'Move up' })).toBeNull();
    await expect(body.queryByRole('menuitem', { name: 'Move down' })).toBeNull();
    await userEvent.click(await body.findByRole('menuitem', { name: 'Move to ▸ Done' }));
    await expect(canvas.getByTestId('last-move')).toHaveTextContent('"beforeId":null');
  },
};

export const States: Story = {
  render: () => (
    <Kanban<{ id: string }>
      columns={[
        { id: 'empty', label: 'Empty', items: [] },
        { id: 'loading', label: 'Loading', items: [] },
        { id: 'error', label: 'Error', items: [] },
        { id: 'restricted', label: 'No access', items: [] },
      ]}
      renderItem={(item) => item.id}
      itemLabel={(id) => id}
      columnLabel={(id) => id}
      canReorder={() => false}
      onMove={() => undefined}
      renderColumnFooter={(column) => (
        <p>
          {
            (
              {
                empty: 'No items yet',
                loading: 'Loading…',
                error: 'Could not load. Retry',
                restricted: 'You do not have access',
              } as Record<string, string>
            )[column.id]
          }
        </p>
      )}
    />
  ),
};
