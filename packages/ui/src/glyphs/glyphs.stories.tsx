import type { Meta, StoryObj } from '@storybook/react-vite';
import { Search, Settings } from 'lucide-react';
import { AGENT_VALUES, AgentMark } from './agent-mark';
import { Icon } from './icon';
import { Logo } from './logo';
import { PRIORITY_VALUES, PriorityGlyph } from './priority-glyph';
import { STATUS_VALUES, StatusGlyph } from './status-glyph';

const STATUS_LABEL = {
  suggested: 'Suggested',
  canceled: 'Canceled',
  backlog: 'Backlog',
  todo: 'To do',
  doing: 'In progress',
  review: 'In review',
  done: 'Done',
} as const;
const PRIORITY_LABEL = {
  urgent: 'Urgent',
  high: 'High',
  medium: 'Medium',
  low: 'Low',
  none: 'No priority',
} as const;
const AGENT_LABEL = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
  loop: 'Loop',
} as const;

const meta = { title: 'Glyphs/All' } satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

function Cell({ caption, children }: { caption: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center gap-2 text-sm text-fg-2">
      {children}
      <span>{caption}</span>
    </div>
  );
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      <h2 className="text-xs font-semibold tracking-eyebrow text-fg-2 uppercase">{title}</h2>
      <div className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-3">{children}</div>
    </section>
  );
}

/** Every value of every glyph. */
export const Values: Story = {
  render: () => (
    <div className="flex w-[720px] flex-col gap-5 bg-surface p-4">
      <Section title="Status">
        {STATUS_VALUES.map((s) => (
          <Cell key={s} caption={STATUS_LABEL[s]}>
            <StatusGlyph status={s} label={STATUS_LABEL[s]} />
          </Cell>
        ))}
      </Section>
      <Section title="Priority">
        {PRIORITY_VALUES.map((p) => (
          <Cell key={p} caption={PRIORITY_LABEL[p]}>
            <PriorityGlyph priority={p} label={PRIORITY_LABEL[p]} />
          </Cell>
        ))}
      </Section>
      <Section title="Agent marks">
        {AGENT_VALUES.map((a) => (
          <Cell key={a} caption={AGENT_LABEL[a]}>
            <AgentMark agent={a} label={AGENT_LABEL[a]} />
          </Cell>
        ))}
        <Cell caption="Pi (fallback)">
          <AgentMark agent="pi" label="Pi" />
        </Cell>
      </Section>
      <Section title="Logo and icons">
        <Cell caption="Logo">
          <Logo label="Wrapt logo" />
        </Cell>
        <Cell caption="Icon, decorative">
          <Icon icon={Search} />
        </Cell>
        <Cell caption="Icon, labelled">
          <Icon icon={Settings} label="Settings" />
        </Cell>
      </Section>
    </div>
  ),
};

/** Sizes: status and priority at 12, 14, 20 and 28 px; agent marks sm, md and chip; logo and icon sizes. */
export const Sizes: Story = {
  render: () => (
    <div className="flex w-[720px] flex-col gap-5 bg-surface p-4">
      <Section title="Status and priority">
        {[12, 14, 20, 28].map((size) => (
          <Cell key={size} caption={`${String(size)} px`}>
            <StatusGlyph status="doing" label={`In progress, ${String(size)}`} size={size} />
            <PriorityGlyph priority="high" label={`High, ${String(size)}`} size={size} />
          </Cell>
        ))}
      </Section>
      <Section title="Agent mark">
        <Cell caption="sm, 18 px">
          <AgentMark agent="claude" label="Claude Code, small" size="sm" />
          <AgentMark agent="codex" label="Codex, small" size="sm" />
          <AgentMark agent="loop" label="Loop, small" size="sm" />
          <AgentMark agent="pi" label="Pi, small" size="sm" />
        </Cell>
        <Cell caption="md, 24 px">
          <AgentMark agent="claude" label="Claude Code, medium" />
          <AgentMark agent="codex" label="Codex, medium" />
          <AgentMark agent="loop" label="Loop, medium" />
          <AgentMark agent="pi" label="Pi, medium" />
        </Cell>
        <Cell caption="chip, 20 px">
          <AgentMark agent="claude" label="Claude Code, chip" size="chip" />
          <AgentMark agent="codex" label="Codex, chip" size="chip" />
          <AgentMark agent="loop" label="Loop, chip" size="chip" />
        </Cell>
      </Section>
      <Section title="Logo and icon">
        <Cell caption="Logo 16, 24, 40">
          <Logo size={16} />
          <Logo size={24} />
          <Logo size={40} />
        </Cell>
        <Cell caption="Icon 16 and 20">
          <Icon icon={Search} />
          <Icon icon={Search} size={20} />
        </Cell>
      </Section>
    </div>
  ),
};
