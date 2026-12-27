import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { mockLoops, type RunRecord } from '@/mocks/loops';
import { withLoopsWorld } from './story-world';

/* The run page over the mock Loops world (fictional data): the real route tree. */

const meta = {
  title: 'Loops/Run page',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

type Story = StoryObj<typeof meta>;

const body = () => within(document.body);
const loop = (key: string) => {
  const found = mockLoops.loops.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};
function addRun(key: string, number: number, changes: Partial<RunRecord>): void {
  const l = loop(key);
  const base = l.runs.at(-1);
  if (!base) throw new Error('no run');
  l.runs.push({
    ...structuredClone(base),
    id: `0198f0c0-6100-7000-8000-${String(number).padStart(12, '0')}`,
    number,
    ...changes,
  });
  l.nextRun = Math.max(l.nextRun, number + 1);
}

/** A failed run: the error in words and what the agent said, then the retry, in the log. */
export const Failed: Story = {
  decorators: [withLoopsWorld('/loops/L-1/runs/11')],
  play: async () => {
    await expect(await body().findByRole('heading', { level: 2, name: 'Run 11' })).toBeVisible();
    await expect(await body().findByRole('table', { name: 'Run log' })).toBeVisible();
  },
};

/** A run with a result waiting for review: the summary chips and the outputs table. */
export const WithOutputs: Story = {
  decorators: [withLoopsWorld('/loops/L-1/runs/14')],
  play: async () => {
    await expect(await body().findByRole('table', { name: 'Outputs' })).toBeVisible();
  },
};

/** A test run: the would-be note opens as its title and Markdown body. */
export const TestPreview: Story = {
  decorators: [
    withLoopsWorld('/loops/L-2/runs/70', {
      setup: () => {
        addRun('L-2', 70, {
          mode: 'test',
          status: 'test',
          outputs: [
            {
              id: '0198f0c0-5100-7000-8000-000000000070',
              kind: 'entity_create',
              tool: 'notes.create',
              target_ref: null,
              proposal_ref: null,
              confidence: null,
              state: 'test',
              preview: {
                title: 'Digest: what changed this week',
                markdown: '## Highlights\n\n- **Four** tasks finished\n\n<script>alert(1)</script>',
              },
              created_at: '2026-10-20T09:00:00Z',
            },
          ],
        });
      },
    }),
  ],
  play: async () => {
    await userEvent.click(await body().findByRole('button', { name: 'Show preview' }));
    const preview = await body().findByRole('region', { name: 'Preview' });
    await expect(within(preview).getByText('Digest: what changed this week')).toBeVisible();
  },
};

/** Someone else's run: the numbers show, the content is the owner's, and the log is not read. */
export const Restricted: Story = {
  decorators: [withLoopsWorld('/loops/L-3/runs/1')],
  play: async () => {
    await expect(await body().findByText('Content is visible to the owner only')).toBeVisible();
  },
};

/** A run in progress, which its owner can cancel. */
export const Running: Story = {
  decorators: [
    withLoopsWorld('/loops/L-2/runs/63', {
      setup: () => {
        addRun('L-2', 63, {
          status: 'running',
          finished_at: null,
          contentOwner: loop('L-2').ownerId,
        });
      },
    }),
  ],
  play: async () => {
    await expect(await body().findByRole('button', { name: 'Cancel run' })).toBeEnabled();
  },
};
