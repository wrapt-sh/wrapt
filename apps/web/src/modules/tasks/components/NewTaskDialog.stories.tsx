import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { labelsQuery, typesQuery } from '../api';
import { auxKey } from '@wrapt/api-client/query';
import { TaskPeopleProvider, storyTeammate } from './story-people';
import type { EditorHostServices } from '@wrapt/editor';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, userEvent, within } from 'storybook/test';
import { NewTaskDialogView } from './NewTaskDialogView';
import { storyRows, storyTypes, storyViewer } from './story-data';

const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
  openRef: () => undefined,
};

/** The shared pickers read the type and tag lists from the query cache. */
function PickerData({ children }: { children: ReactNode }) {
  const [client] = useState(() => {
    const created = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
    created.setQueryData(typesQuery().queryKey, storyTypes);
    created.setQueryData(labelsQuery().queryKey, storyRows[0]?.labels ?? []);
    created.setQueryData(auxKey('shell', 'person', { id: storyTeammate.id }), storyTeammate);
    return created;
  });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

const meta = {
  decorators: [
    (Story) => (
      <PickerData>
        <Story />
      </PickerData>
    ),
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
  ],
  title: 'Modules/Tasks/New task',
  component: NewTaskDialogView,
  args: {
    types: storyTypes.map((type) => ({
      ...type,
      template_md: '## Context\n\n',
      fields: [
        {
          id: 'kind',
          key: 'kind',
          label: 'Kind',
          entity_type: 'task',
          type: 'select',
          position: 0,
          required: false,
          options: { choices: ['feature', 'bug', 'chore'] },
          rule: {},
          archived_at: null,
        },
      ],
    })),
    labels: storyRows[0]?.labels ?? [],
    viewer: storyViewer,
    seen: ['person-2'],
    prefill: {},
    services,
    onCreate: fn(() => Promise.resolve({ key: 'T-42' })),
    upload: fn(() => Promise.resolve()),
    onClose: fn(),
  },
} satisfies Meta<typeof NewTaskDialogView>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Open: Story = {
  play: async ({ args, mount }) => {
    // Await React's act scope while the public editor entry resolves its lazy chunk.
    await mount();
    const dialog = within(await within(document.body).findByRole('dialog', { name: 'New task' }));
    // The public editor chunk is lazy; a shared CI runner may need more than the default 5 s.
    await dialog.findByRole('textbox', { name: 'Description' }, { timeout: 15_000 });
    await userEvent.type(
      dialog.getByRole('textbox', { name: 'Title' }),
      'Review the onboarding flow',
    );
    await expect(dialog.queryByRole('button', { name: /^Project/ })).toBeNull();
    await userEvent.click(dialog.getByRole('checkbox', { name: 'Create more' }));
    await userEvent.click(dialog.getByRole('button', { name: 'Create task' }));
    await expect(args.onCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        title: 'Review the onboarding flow',
        description_md: '',
      }),
      expect.any(String),
    );
    await expect(dialog.getByRole('textbox', { name: 'Title' })).toHaveValue('');
    await expect(dialog.getByRole('textbox', { name: 'Title' })).toHaveFocus();
  },
};
export const Validation: Story = {
  play: async ({ mount }) => {
    await mount();
    const dialog = within(await within(document.body).findByRole('dialog', { name: 'New task' }));
    await dialog.findByRole('textbox', { name: 'Description' }, { timeout: 15_000 });
    await userEvent.click(dialog.getByRole('button', { name: 'Create task' }));
    await expect(dialog.getByRole('textbox', { name: 'Title' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
    await expect(dialog.getByRole('alert')).toHaveTextContent('Title is required.');
  },
};
export const WithAttachments: Story = {
  play: async ({ args, mount }) => {
    await mount();
    const dialog = within(await within(document.body).findByRole('dialog', { name: 'New task' }));
    await dialog.findByRole('textbox', { name: 'Description' }, { timeout: 15_000 });
    await userEvent.type(dialog.getByRole('textbox', { name: 'Title' }), 'Spec review');
    await userEvent.upload(
      dialog.getByLabelText('Choose files'),
      new File(['brief'], 'brief.txt', { type: 'text/plain' }),
    );
    await expect(dialog.getByText('brief.txt')).toBeVisible();
    await userEvent.click(dialog.getByRole('button', { name: 'Create task' }));
    await expect(args.upload).toHaveBeenCalledWith(expect.any(File), 'T-42');
  },
};
