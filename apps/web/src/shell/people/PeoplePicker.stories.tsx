import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { QueryClientProvider } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import {
  createApiFromRequest,
  type HttpMethod,
  type PlatformPath,
  type RequestOptions,
} from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { createFixtureServices } from '@/test/fixtures/services';
import { newQueryClient, ok } from '@/test/data-layer';
import { withShell } from '@/test/with-shell';
import type { Person } from './api';
import { PeoplePicker } from './PeoplePicker';

const people: Person[] = [
  { id: 'u-member', handle: '@maya', display_name: 'Maya Lind', avatar_url: null, active: true },
  { id: 'tom', handle: '@tom', display_name: 'Tom Becker', avatar_url: null, active: true },
  { id: 'ines', handle: '@ines', display_name: 'Ines Moreau', avatar_url: null, active: true },
  { id: 'lena', handle: '@lena', display_name: 'Lena Vogel', avatar_url: null, active: false },
];
const services = createFixtureServices({
  api: createApiFromRequest(
    <T,>(_method: HttpMethod, path: PlatformPath, options?: RequestOptions) => {
      const q = String(options?.query?.['q'] ?? '').toLowerCase();
      const ids = String(options?.query?.['ids'] ?? '').split(',');
      return Promise.resolve(
        ok({
          items: people.filter((person) =>
            path === '/api/v1/users:batchGet'
              ? ids.includes(person.id)
              : person.active &&
                `${person.display_name} ${person.handle}`.toLowerCase().includes(q),
          ),
          next_cursor: null,
        } as T),
      );
    },
  ),
});

function PickerStory({
  multiple = false,
  disabled = false,
}: {
  multiple?: boolean;
  disabled?: boolean;
}) {
  const [single, setSingle] = useState<string | null>(null);
  const [many, setMany] = useState<string[]>(['tom', 'ines']);
  const [state] = useState(() => {
    const queryClient = newQueryClient();
    const layer = createDataLayer(queryClient, {
      registry: services.registry,
      viewer: () => ({ role: 'member', features: [] }),
    });
    setDataLayer(layer);
    return { queryClient, layer };
  });
  useEffect(
    () => () => {
      state.layer.dispose();
      state.queryClient.clear();
      setDataLayer(undefined);
    },
    [state],
  );
  return (
    <QueryClientProvider client={state.queryClient}>
      <main className="min-h-96 bg-bg p-8 text-fg">
        <h1 className="mb-6 text-xl font-semibold">Sample task</h1>
        <div className="space-y-2">
          <p className="text-sm font-medium text-fg-2">{multiple ? 'Participants' : 'Assignee'}</p>
          {multiple ? (
            <PeoplePicker
              label="Participants"
              multiple
              value={many}
              onChange={setMany}
              disabled={disabled}
            />
          ) : (
            <PeoplePicker
              label="Assignee"
              value={single}
              onChange={setSingle}
              allowNone
              disabled={disabled}
            />
          )}
        </div>
      </main>
    </QueryClientProvider>
  );
}
const meta = {
  title: 'Shell/PeoplePicker',
  component: PickerStory,
  decorators: [withShell({ services })],
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PickerStory>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Single: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement),
      body = within(document.body);
    const trigger = canvas.getByRole('combobox', { name: 'Assignee' });
    await userEvent.click(trigger);
    const input = await body.findByRole('combobox', { name: 'Search people' });
    await userEvent.type(input, 'to');
    await body.findByRole('option', { name: /Tom Becker @tom/ });
    await userEvent.keyboard('{Enter}');
    await waitFor(() => expect(trigger).toHaveTextContent('Tom Becker'));
    await expect(trigger).toHaveFocus();
    // Leave the popup open so axe audits the search input and the single-selection listbox.
    await userEvent.click(trigger);
    await body.findByRole('listbox', { name: 'People' });
  },
};
export const Multiple: Story = {
  args: { multiple: true },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement),
      body = within(document.body);
    await canvas.findByRole('button', { name: 'Remove Tom Becker' });
    await canvas.findByRole('button', { name: 'Remove Ines Moreau' });
    await userEvent.click(canvas.getByRole('combobox', { name: 'Participants' }));
    const list = await body.findByRole('listbox', { name: 'People' });
    await body.findByRole('option', { name: /Tom Becker/ });
    await expect(list).toHaveAttribute('aria-multiselectable', 'true');
    await userEvent.keyboard('{ArrowDown}{ArrowDown}{ArrowDown}');
    await expect(within(list).getAllByRole('option', { selected: true })).toHaveLength(2);
  },
};
export const Disabled: Story = {
  args: { multiple: true, disabled: true },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('combobox', { name: 'Participants' })).toBeDisabled();
    await expect(await canvas.findByRole('button', { name: 'Remove Tom Becker' })).toBeDisabled();
  },
};
