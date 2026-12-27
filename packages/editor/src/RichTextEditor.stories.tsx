import type { Meta, StoryObj } from '@storybook/react-vite';
import { Suspense, useState, type ReactElement } from 'react';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import * as Y from 'yjs';
import { XML_FIELD } from './collab/index.ts';
import { RichTextEditor } from './index.ts';
import { createMemoryNetwork } from './testing/index.ts';
import type { CollabConnector, EditorHostServices } from './types.ts';
import { MOD_KEY, sameColor, slotToken, toRgba, tokenRgba } from './test/browser-utils.ts';

/** The shell's chip is a link (ADR-0027); the stories use an anchor so axe sees the real case. */
const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };
const TOM = { id: 'user-tom-becker', name: 'Tom Becker' };

const TITLES: Record<string, string> = {
  'T-205': 'Fix the invoice export',
  'N-12': 'Release checklist',
  'M-41@01:40': 'Planning call',
};

const PEOPLE = [
  { user_id: 'user-tom-becker', handle: '@tom', name: 'Tom Becker' },
  { user_id: 'user-maya-ortiz', handle: '@maya', name: 'Maya Ortiz' },
  { user_id: 'user-priya-nair', handle: '@priya', name: 'Priya Nair' },
];

function makeServices(openRef = fn()): EditorHostServices {
  return {
    searchRefs: () => Promise.resolve([]),
    searchPeople: (q) =>
      Promise.resolve(
        PEOPLE.filter(
          (person) =>
            person.handle.includes(q.toLowerCase()) ||
            person.name.toLowerCase().includes(q.toLowerCase()),
        ),
      ),
    renderChip: (ref) => (
      <a href={`/r/${ref}`} style={{ color: 'var(--accent-ink)' }}>
        {ref} · {TITLES[ref] ?? 'Untitled'}
      </a>
    ),
    openRef,
    fileUrl: () => undefined,
  };
}

const ADR_0027_SET = import.meta.glob('../fixtures/markdown/*/canonical.md', {
  query: '?raw',
  import: 'default',
  eager: true,
});

/** The canonical Markdown of golden fixtures, one block kind each (fixtures/README.md). */
function fixtures(names: string[]): string {
  return names
    .map((name) => {
      const text = ADR_0027_SET[`../fixtures/markdown/${name}/canonical.md`];
      if (text === undefined) throw new Error(`no fixture ${name}`);
      return text.trimEnd();
    })
    .join('\n\n');
}

/** Every block and mark the schema has, in an order that keeps neighbouring lists apart. */
const NOTE_MARKDOWN = fixtures([
  'node-heading-levels',
  'node-paragraph',
  'mark-bold-italic-strike',
  'mark-underline-highlight',
  'mark-link',
  'mark-code',
  'node-entity-ref',
  'node-mention',
  'node-bullet-list-nested',
  'node-code-block',
  'node-ordered-list-nested',
  'node-blockquote-nested',
  'node-task-list',
  'node-callout-note',
  'node-callout-warning',
  'node-callout-tip',
  'node-callout-caution',
  'node-details',
  'node-table-aligned',
  'node-entity-card',
  'node-child-page',
  'node-harness-image',
  'node-harness-file',
  'node-horizontal-rule',
  'node-hard-break',
]);

function Frame({ children, wide = false }: { children: ReactElement; wide?: boolean }) {
  return (
    <div style={{ width: wide ? 960 : 640, maxWidth: '100vw', padding: 16 }}>
      <Suspense fallback={<p>Loading editor</p>}>{children}</Suspense>
    </div>
  );
}

const meta = {
  title: 'Editor/RichTextEditor',
  component: RichTextEditor,
  decorators: [
    (Story) => (
      <Frame>
        <Story />
      </Frame>
    ),
  ],
  args: { preset: 'comment', services: makeServices() },
} satisfies Meta<typeof RichTextEditor>;
export default meta;
type Story = StoryObj<typeof meta>;

/** The textbox once the lazy chunks have loaded and the editor is editable. */
async function editableBox(root: HTMLElement, name: string): Promise<HTMLElement> {
  const box = await within(root).findByRole('textbox', { name }, { timeout: 15000 });
  await waitFor(() => expect(box).toHaveAttribute('aria-readonly', 'false'), { timeout: 15000 });
  return box;
}

export const Comment: Story = {
  args: {
    preset: 'comment',
    value: 'Looks good. See [[T-205]], thanks @maya.',
    placeholder: 'Write a comment',
    ariaLabel: 'Comment',
    autoFocus: true,
    onChange: fn(),
    onSubmit: fn(),
  },
  play: async ({ canvasElement, args }) => {
    const box = await editableBox(canvasElement, 'Comment');
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('group', { name: 'Formatting' })).toBeVisible();
    await expect(canvas.getByRole('button', { name: 'Bold' })).toBeVisible();
    // A comment cannot create headings: the Markdown shortcut stays text.
    await waitFor(() => expect(box).toHaveFocus());
    await userEvent.keyboard(' ## not a heading');
    await expect(box.querySelector('h2')).toBeNull();
    await waitFor(() => expect(args.onChange).toHaveBeenCalled(), { timeout: 5000 });
    await userEvent.keyboard(`{${MOD_KEY}>}{Enter}{/${MOD_KEY}}`);
    await waitFor(() => expect(args.onSubmit).toHaveBeenCalledOnce());
    await expect(args.onSubmit).toHaveBeenCalledWith(expect.stringContaining('## not a heading'));
  },
};

export const Description: Story = {
  args: {
    preset: 'description',
    value:
      '## Goal\n\nExport invoices as CSV.\n\n| field | type |\n| --- | --- |\n| total | number |\n',
    ariaLabel: 'Description',
    onChange: fn(),
  },
  play: async ({ canvasElement }) => {
    const box = await editableBox(canvasElement, 'Description');
    await expect(box.querySelector('h2')).toHaveTextContent('Goal');
    await expect(box.querySelector('table')).not.toBeNull();
    await expect(within(canvasElement).getByRole('button', { name: 'Heading 2' })).toBeVisible();
  },
};

export const Draft: Story = {
  args: {
    preset: 'draft',
    value: 'This message is clearly longer than the forty characters allowed.',
    maxLength: 40,
    placeholder: 'Message',
    ariaLabel: 'Message',
  },
  play: async ({ canvasElement }) => {
    await editableBox(canvasElement, 'Message');
    const counter = await waitFor(() => {
      const found = canvasElement.querySelector('.wrapt-counter');
      if (found === null) throw new Error('no counter yet');
      return found;
    });
    await expect(counter).toHaveTextContent(/^Over by \d+$/);
    await expect(counter).toBeVisible();
    await expect(counter).toHaveAttribute('data-over', 'true');
  },
};

export const Note: Story = {
  args: { preset: 'note', value: NOTE_MARKDOWN, ariaLabel: 'Note', onChange: fn() },
  decorators: [
    (Story) => (
      <Frame wide>
        <Story />
      </Frame>
    ),
  ],
  play: async ({ canvasElement }) => {
    const box = await editableBox(canvasElement, 'Note');
    const has = (selector: string): Promise<void> =>
      expect(box.querySelector(selector)).not.toBeNull();
    for (const selector of [
      'h1',
      'h2',
      'h3',
      'strong',
      'em',
      's',
      'u',
      'mark',
      'a[href]',
      'code',
      'pre',
      'ul',
      'ol',
      'blockquote',
      '[data-type="taskList"]',
      '[data-type="callout"]',
      '[data-type="details"]',
      'table',
      '[data-type="entity-ref"]',
      '[data-type="entity-card"]',
      '[data-type="child-page"]',
      '[data-type="harness-image"]',
      '[data-type="harness-file"]',
      '[data-type="mention"]',
      'hr',
      'br',
    ]) {
      await has(selector);
    }
    // One interactive element per chip, none nested.
    await expect(box.querySelectorAll('[role="button"]:has(a)')).toHaveLength(0);
  },
};

/** The mockup's page typography (UI5): 16 px body at 1.62, headings 30/23/19 px, Notion-like blocks. */
const PAGE_MARKDOWN = [
  '# Onboarding checklist',
  'A short paragraph in the reading size, with **bold**, *italic* and `inline code`.',
  '## Goals',
  '- First goal',
  '- Second goal',
  '### Steps',
  '1. Create the account',
  '2. Invite the team',
  '- [ ] Review the plan',
  '- [x] Book the kickoff',
  '> [!NOTE]\n> Callouts keep their icon and a sunken background.',
  '> A quote with a bar in the text colour.',
  '```ts\nconst answer = 42;\n```',
  '---',
  'The last paragraph.',
].join('\n\n');

export const NotePage: Story = {
  args: { preset: 'note', value: PAGE_MARKDOWN, ariaLabel: 'Note', onChange: fn() },
  decorators: [
    (Story) => (
      <Frame wide>
        <div style={{ width: 708 }}>
          <Story />
        </div>
      </Frame>
    ),
  ],
  play: async ({ canvasElement }) => {
    const box = await editableBox(canvasElement, 'Note');
    const size = (selector: string): string => {
      const el = box.querySelector(selector);
      if (el === null) throw new Error(`no ${selector}`);
      return getComputedStyle(el).fontSize;
    };
    await expect(size('h1')).toBe('30px');
    await expect(size('h2')).toBe('23px');
    await expect(size('h3')).toBe('19px');
    await expect(size('p')).toBe('16px');
    await expect(size('blockquote')).toBe('17px');
    await expect(size('pre')).toBe('13.5px');
    await expect(getComputedStyle(box).lineHeight).toBe('25.92px');
    // the callout and the code block sit on the sunken surface, as in the mockup
    const callout = box.querySelector('[data-type="callout"]');
    await expect(callout === null ? '' : getComputedStyle(callout).borderRadius).toBe('6px');
  },
};

/** The slash menu over the page (mockup `.slash`). */
export const NoteSlashMenu: Story = {
  args: { preset: 'note', value: '', ariaLabel: 'Note', onChange: fn() },
  decorators: [
    (Story) => (
      <Frame wide>
        <div style={{ width: 708, minHeight: 460 }}>
          <Story />
        </div>
      </Frame>
    ),
  ],
  play: async ({ canvasElement }) => {
    const box = await editableBox(canvasElement, 'Note');
    await userEvent.click(box);
    await userEvent.keyboard('/');
    const list = await within(document.body).findByRole('listbox', { name: 'Blocks' });
    await expect(list).toBeVisible();
    const frame = list.closest('.slash');
    await expect(frame === null ? '' : getComputedStyle(frame).width).toBe('320px');
    await expect(within(list).getAllByRole('option').length).toBeGreaterThan(10);
    await userEvent.keyboard('{Escape}');
  },
};

export const ReadOnly: Story = {
  args: {
    preset: 'note',
    value: '# Release notes\n\nShipped with [[T-205]] on **Friday**.\n',
    readOnly: true,
    ariaLabel: 'Release notes',
  },
  play: async ({ canvasElement }) => {
    const box = await within(canvasElement).findByRole('textbox', { name: 'Release notes' });
    await waitFor(() => expect(box).toHaveAttribute('aria-readonly', 'true'));
    await expect(within(canvasElement).queryByRole('group', { name: 'Formatting' })).toBeNull();
    await userEvent.click(box);
    await userEvent.keyboard('typing changes nothing');
    await expect(box).not.toHaveTextContent('typing changes nothing');
  },
};

/** A document that already holds a node this schema does not know (written by a newer client). */
const seedUnknownNode: CollabConnector = (session) => {
  session.doc.transact(() => {
    const fragment = session.doc.getXmlFragment(XML_FIELD);
    const paragraph = new Y.XmlElement('paragraph');
    paragraph.insert(0, [new Y.XmlText('Written by a newer client.')]);
    fragment.insert(0, [paragraph, new Y.XmlElement('hologram')]);
  });
  return createMemoryNetwork().connect(session);
};

export const ContentError: Story = {
  args: {
    preset: 'note',
    ariaLabel: 'Note',
    collab: { docRef: 'N-99', connect: seedUnknownNode, user: MAYA },
    onContentError: fn(),
  },
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    const alert = await canvas.findByRole('alert', {}, { timeout: 15000 });
    await expect(alert).toHaveTextContent(/hologram/);
    await expect(alert).toHaveTextContent(/read-only/);
    await waitFor(() => expect(args.onContentError).toHaveBeenCalled());
    const box = await canvas.findByRole('textbox', { name: 'Note' });
    await expect(box).toHaveAttribute('aria-readonly', 'true');
  },
};

function Pair() {
  const [network] = useState(() => createMemoryNetwork());
  const services = useState(() => makeServices())[0];
  return (
    <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 16 }}>
      {[
        { user: MAYA, name: "Maya's note" },
        { user: TOM, name: "Tom's note" },
      ].map(({ user, name }) => (
        <RichTextEditor
          key={user.id}
          preset="note"
          ariaLabel={name}
          services={services}
          collab={{ docRef: 'N-42', connect: network.connect, user }}
        />
      ))}
    </div>
  );
}

/** Two editors on one in-memory room: typing in one shows in the other with a caret and a name. */
export const Collaboration: Story = {
  decorators: [
    (Story) => (
      <Frame wide>
        <Story />
      </Frame>
    ),
  ],
  render: () => <Pair />,
  play: async ({ canvasElement }) => {
    const maya = await editableBox(canvasElement, "Maya's note");
    const tom = await editableBox(canvasElement, "Tom's note");
    await userEvent.click(maya);
    await userEvent.keyboard('Hello from Maya');
    await waitFor(() => expect(tom).toHaveTextContent('Hello from Maya'));
    // Tom sees Maya's caret in her slot colour with her name above it.
    const label = await waitFor(() => {
      const found = tom.querySelector<HTMLElement>('.wrapt-caret__label');
      if (found === null) throw new Error('no remote caret yet');
      return found;
    });
    await expect(label).toHaveTextContent('Maya Ortiz');
    const caret = label.closest<HTMLElement>('.wrapt-caret');
    if (caret === null) throw new Error('the name tag is outside a caret');
    const border = toRgba(getComputedStyle(caret).borderRightColor);
    await expect(border.a).toBe(1);
    await expect(sameColor(border, tokenRgba(slotToken(caret)))).toBe(true);
  },
};
