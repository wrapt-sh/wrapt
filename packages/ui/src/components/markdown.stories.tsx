import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { Markdown } from './markdown';

const meta = {
  title: 'Components/Markdown',
  component: Markdown,
  decorators: [
    (Story) => (
      <div className="max-w-2xl bg-surface p-5">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof Markdown>;
export default meta;
type Story = StoryObj<typeof meta>;

const kitchenSink = `## Release notes

The **company workspace** keeps *work and context* together. See [[T-205|the rollout task]] and ask @maya. ~~Old plan~~ is archived.

- Read the proposal
- Check the \`version\`

1. Review the change
2. Ship it

> A small change, with its evidence close by.

\`\`\`ts
const ready = true;
\`\`\`

| Area | State |
| --- | --- |
| Shell | Ready |
| Comments | In review |

- [x] Read the plan
- [ ] Check the result

[Full notes](https://wrapt.example/notes) · https://wrapt.example

![A sketch of the new shell](https://images.wrapt.example/shell.png)
`;

export const KitchenSink: Story = {
  args: {
    markdown: kitchenSink,
    renderRef: (ref, label) => (
      <a className="rounded-xs bg-accent-soft px-1 text-accent-ink underline" href={`/r/${ref}`}>
        {label ?? ref}
      </a>
    ),
    renderMention: (handle) => (
      <span className="rounded-xs bg-accent-soft px-1 text-accent-ink">@{handle}</span>
    ),
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('table')).toBeVisible();
    await expect(canvas.getByRole('button', { name: 'Copy' })).toBeVisible();
    await expect(canvas.queryByRole('img')).not.toBeInTheDocument();
    await expect(
      canvas.getByRole('button', { name: 'Image from images.wrapt.example · Load' }),
    ).toBeVisible();
  },
};

export const XssFixture: Story = {
  args: {
    markdown: `## Untrusted content

<script>alert('untrusted')</script>

<img src=x onerror="alert('untrusted')">

<iframe src="https://wrapt.example"></iframe>

[Script](javascript:alert) [Data](data:text/html,alert) [Legacy](vbscript:alert)

<!-- <img src=x onerror=alert()> -->

The surrounding text stays readable. [[T-205]] @maya
`,
  },
  play: async ({ canvasElement }) => {
    await expect(canvasElement.querySelector('script, iframe, img')).toBeNull();
    await expect(within(canvasElement).queryByRole('link')).not.toBeInTheDocument();
  },
};

export const LongComment: Story = {
  args: {
    markdown: `## Investigation notes\n\n${Array.from({ length: 30 }, (_, i) => `**Observation ${String(i + 1)}.** The review of [[T-205]] has enough detail to follow the decision. @maya will check the next step. Long URLs and inline code wrap within the comment column without widening the surrounding page.\n\n> Evidence stays beside the decision, even in a long conversation.`).join('\n\n')}`,
  },
};
