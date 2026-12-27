import type { Meta, StoryObj } from '@storybook/react-vite';
import { useEffect, useRef, useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { Kbd } from './kbd';
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandFooter,
  CommandInput,
  CommandList,
  CommandStatus,
  type CommandGroupData,
} from './command';

// ---------------------------------------------------------------------------------------------
// Fictional data (`.example` domains only; no real people or companies)
// ---------------------------------------------------------------------------------------------

interface Entry {
  id: string;
  title: string;
  hint?: string;
  children?: readonly Entry[];
}
type Section = CommandGroupData<Entry>;

const NAV: Section = {
  id: 'navigation',
  label: 'Navigation',
  items: [
    { id: 'nav-home', title: 'Go to Home', hint: 'g h' },
    { id: 'nav-inbox', title: 'Go to Inbox', hint: 'g i' },
    { id: 'nav-tasks', title: 'Go to Tasks', hint: 'g t' },
  ],
};
const TASKS: Section = {
  id: 'tasks',
  label: 'Tasks',
  items: [
    { id: 'T-101', title: 'T-101 Rewrite the onboarding email' },
    { id: 'T-102', title: 'T-102 Fix the tax rounding bug' },
  ],
};
const PEOPLE: Section = {
  id: 'people',
  label: 'People',
  items: [{ id: 'P-7', title: 'P-7 Tamara Okafor, tamara@acme.example' }],
};
const NOTES: Section = {
  id: 'notes',
  label: 'Notes',
  items: [{ id: 'N-12', title: 'N-12 Tax calendar for the quarter' }],
};
const ALL_SEARCHABLE = [TASKS, PEOPLE, NOTES];

function searchSections(query: string): Section[] {
  const q = query.trim().toLowerCase();
  if (!q) return [];
  return ALL_SEARCHABLE.map((s) => ({
    id: s.id,
    label: s.label,
    items: s.items.filter((e) => e.title.toLowerCase().includes(q)),
  })).filter((s) => s.items.length > 0);
}

const countOptions = (sections: Section[]) => sections.reduce((n, s) => n + s.items.length, 0);

// ---------------------------------------------------------------------------------------------
// Story wrapt
// ---------------------------------------------------------------------------------------------

function Footer() {
  return (
    <CommandFooter>
      <span>
        <Kbd>↑</Kbd> <Kbd>↓</Kbd> to move
      </span>
      <span>
        <Kbd>Enter</Kbd> to open
      </span>
    </CommandFooter>
  );
}

function Row({ entry }: { entry: Entry }) {
  return (
    <>
      <span className="min-w-0 flex-1 truncate">{entry.title}</span>
      {entry.hint ? <span className="shrink-0 text-xs text-fg-2">{entry.hint}</span> : null}
    </>
  );
}

/** The one place the frame is assembled; every story goes through it. */
function Frame({
  groups,
  value,
  onValueChange,
  placeholder = 'Search or run a command…',
  status,
  empty,
  onSelect,
  onInputKeyDown,
  activeId,
  defaultActiveId,
  onActiveIdChange,
  multiselectable,
  selectedIds,
}: {
  groups: Section[];
  value: string;
  onValueChange: (v: string) => void;
  placeholder?: string;
  status?: string;
  empty?: string;
  onSelect: (e: Entry) => void;
  onInputKeyDown?: (e: React.KeyboardEvent<HTMLInputElement>) => void;
  activeId?: string | null;
  defaultActiveId?: string | null;
  onActiveIdChange?: (id: string | null) => void;
  multiselectable?: boolean;
  selectedIds?: ReadonlySet<string>;
}) {
  return (
    <CommandDialog open onOpenChange={() => undefined} label="Command palette">
      <Command
        groups={groups}
        value={value}
        onValueChange={onValueChange}
        onSelect={(_id, entry) => {
          onSelect(entry);
        }}
        renderItem={(entry) => <Row entry={entry} />}
        {...(activeId === undefined ? {} : { activeId })}
        {...(defaultActiveId === undefined ? {} : { defaultActiveId })}
        {...(onActiveIdChange ? { onActiveIdChange } : {})}
        {...(multiselectable === undefined ? {} : { multiselectable })}
        {...(selectedIds === undefined ? {} : { selectedIds })}
      >
        <CommandInput
          aria-label="Search commands"
          placeholder={placeholder}
          {...(onInputKeyDown ? { onKeyDown: onInputKeyDown } : {})}
        />
        <CommandStatus>{status}</CommandStatus>
        <CommandEmpty>{empty}</CommandEmpty>
        <CommandList aria-label="Results" />
        <Footer />
      </Command>
    </CommandDialog>
  );
}

/** Shows the row's text (title and key hint), as the option's text content reads. */
function Picked({ entry }: { entry: Entry | null }) {
  return (
    <output data-testid="picked" className="text-md text-fg-2">
      {entry ? `Picked: ${entry.title}${entry.hint ?? ''}` : ''}
    </output>
  );
}

// ---------------------------------------------------------------------------------------------
// Shared assertions (check 5, run in every story)
// ---------------------------------------------------------------------------------------------

const body = () => within(document.body);

/** The combobox/listbox wiring (check 5). Needs at least one option rendered. */
async function expectComboboxSemantics(listName = 'Results') {
  const input = await body().findByRole('combobox');
  await expect(input).toHaveAttribute('aria-expanded', 'true');
  await expect(input).toHaveAttribute('aria-autocomplete', 'list');
  const listbox = await body().findByRole('listbox');
  await expect(listbox).toHaveAccessibleName(listName);
  await expect(input.getAttribute('aria-controls')).toBe(listbox.id);
  await expect(listbox.id).not.toBe('');
  const status = document.querySelector('[data-slot="command-status"]');
  await expect(status).not.toBeNull();
  await expect(status?.getAttribute('aria-live')).toBe('polite');
  return { input, listbox };
}

const options = () => body().queryAllByRole('option');
const highlighted = () => options().filter((o) => o.hasAttribute('data-highlighted'));

/** `aria-activedescendant` names exactly the option that carries `data-highlighted`. */
async function expectActiveIsHighlighted(input: HTMLElement) {
  await waitFor(async () => {
    const active = input.getAttribute('aria-activedescendant');
    await expect(active).toBeTruthy();
    const marked = highlighted();
    await expect(marked).toHaveLength(1);
    await expect(marked[0]?.id).toBe(active);
  });
  const active = input.getAttribute('aria-activedescendant');
  return document.getElementById(active ?? '');
}

async function press(key: string) {
  await userEvent.keyboard(key);
}

// ---------------------------------------------------------------------------------------------
// Meta
// ---------------------------------------------------------------------------------------------

const meta: Meta = {
  title: 'Components/Command',
  parameters: { layout: 'fullscreen' },
};
export default meta;
type Story = StoryObj;

// ---------------------------------------------------------------------------------------------
// Check 1: async grouped results
// ---------------------------------------------------------------------------------------------

function AsyncDemo() {
  const [query, setQuery] = useState('');
  const [sections, setSections] = useState<Section[]>([]);
  const [phase, setPhase] = useState<'idle' | 'loading' | 'done'>('idle');
  const [picked, setPicked] = useState<Entry | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(
    () => () => {
      clearTimeout(timer.current);
    },
    [],
  );

  const onValueChange = (next: string) => {
    setQuery(next);
    clearTimeout(timer.current);
    if (!next.trim()) {
      setSections([]);
      setPhase('idle');
      return;
    }
    setPhase('loading');
    timer.current = setTimeout(() => {
      const found = searchSections(next);
      setSections(found);
      setPhase('done');
    }, 300);
  };

  const status =
    phase === 'loading'
      ? 'Searching…'
      : phase === 'done' && sections.length > 0
        ? `${String(countOptions(sections))} results`
        : '';

  return (
    <div className="p-4">
      <Picked entry={picked} />
      <Frame
        groups={sections}
        value={query}
        onValueChange={onValueChange}
        status={status}
        empty={phase === 'done' ? `No results for “${query.trim()}”` : ''}
        onSelect={setPicked}
      />
    </div>
  );
}

/** Groups arrive after 300 ms; the loading and empty states are announced. */
export const AsyncGrouped: Story = {
  render: () => <AsyncDemo />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    await expect(options()).toHaveLength(0);

    await userEvent.type(input, 'ta');
    // Loading is announced through the polite status region.
    const status = document.querySelector('[data-slot="command-status"]');
    await waitFor(() => expect(status).toHaveTextContent('Searching…'));
    await expect(options()).toHaveLength(0);

    // Groups arrive: "ta" matches a task, a person and a note.
    await waitFor(() => expect(options().length).toBeGreaterThan(0), { timeout: 2000 });
    const { listbox } = await expectComboboxSemantics();
    for (const label of ['Tasks', 'People', 'Notes']) {
      const group = within(listbox).getByRole('group', { name: label });
      // The accessible name comes from the visible label.
      const labelledBy = group.getAttribute('aria-labelledby');
      await expect(labelledBy).toBeTruthy();
      await expect(document.getElementById(labelledBy ?? '')).toHaveTextContent(label);
      // Options are inside their group, which is inside the listbox.
      await expect(within(group).getAllByRole('option').length).toBeGreaterThan(0);
    }
    for (const option of options()) {
      await expect(listbox.contains(option)).toBe(true);
      await expect(option.closest('[role="group"]')).not.toBeNull();
    }
    await waitFor(() => expect(status).toHaveTextContent(`${String(options().length)} results`));

    // Arrow keys move the active descendant (check 5).
    await press('{ArrowDown}');
    const first = await expectActiveIsHighlighted(input);
    await press('{ArrowDown}');
    const second = await expectActiveIsHighlighted(input);
    await expect(second).not.toBe(first);

    // The empty state is announced.
    await userEvent.clear(input);
    await userEvent.type(input, 'zzz');
    await waitFor(() => expect(document.body).toHaveTextContent('No results for “zzz”'), {
      timeout: 2000,
    });
    await expect(options()).toHaveLength(0);
    const empty = document.querySelector('[data-slot="command-empty"]');
    await expect(empty?.getAttribute('aria-live')).toBe('polite');
    await expect(input).toHaveAttribute('aria-expanded', 'true');
  },
};

// ---------------------------------------------------------------------------------------------
// Check 2: selection stays put while server results merge
// ---------------------------------------------------------------------------------------------

/** `seed` starts with the first item active, as a caller that wants Enter to work at once would. */
function StabilityDemo({ seed = false }: { seed?: boolean }) {
  const [sections, setSections] = useState<Section[]>([NAV]);
  const [query, setQuery] = useState('');
  const [picked, setPicked] = useState<Entry | null>(null);
  useEffect(() => {
    const t = setTimeout(() => {
      setSections([TASKS, NAV]);
    }, 400);
    return () => {
      clearTimeout(t);
    };
  }, []);
  return (
    <div className="p-4">
      <Picked entry={picked} />
      <Frame
        groups={sections}
        value={query}
        onValueChange={setQuery}
        {...(seed ? { defaultActiveId: 'nav-home' } : {})}
        status={`${String(countOptions(sections))} results`}
        onSelect={setPicked}
      />
    </div>
  );
}

/** Case 1: the user moved; a group is inserted above; the highlighted item is still the same one. */
export const SelectionStability: Story = {
  render: () => <StabilityDemo seed />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    // Local items render at once.
    await waitFor(() => expect(options()).toHaveLength(3));
    await expectComboboxSemantics();

    await press('{ArrowDown}');
    await press('{ArrowDown}');
    const before = await expectActiveIsHighlighted(input);
    const beforeId = before?.id;
    const beforeText = before?.textContent ?? '';
    await expect(beforeText.length).toBeGreaterThan(0);

    // 400 ms later a group is inserted above the highlighted one.
    await waitFor(() => expect(options()).toHaveLength(5), { timeout: 2000 });
    const after = await expectActiveIsHighlighted(input);
    await expect(after?.textContent).toBe(beforeText);
    await expect(after?.id).toBe(beforeId);
    await expect(after?.hasAttribute('data-highlighted')).toBe(true);
    // The item moved down: it is no longer the second option in the DOM.
    await expect(options().indexOf(after as HTMLElement)).toBe(4);
    await expectComboboxSemantics();

    // Enter selects that very item.
    await press('{Enter}');
    await waitFor(() =>
      expect(within(document.body).getByTestId('picked')).toHaveTextContent(
        `Picked: ${beforeText}`,
      ),
    );
  },
};

/** Case 2: the user has not moved; results arrive; the first item is highlighted. */
export const SelectionStabilityUntouched: Story = {
  render: () => <StabilityDemo />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    await waitFor(() => expect(options()).toHaveLength(3));
    // Typing is not moving: no arrow key is pressed.
    await userEvent.type(input, 'a');
    await expectActiveIsHighlighted(input);

    await waitFor(() => expect(options()).toHaveLength(5), { timeout: 2000 });
    const active = await expectActiveIsHighlighted(input);
    await expect(active).toBe(options()[0]);
    await expect(active).toHaveTextContent('T-101');
    await expectComboboxSemantics();
  },
};

// ---------------------------------------------------------------------------------------------
// Check 3: command sub-pages
// ---------------------------------------------------------------------------------------------

interface Page {
  title: string;
  sections: Section[];
  /** The id of the item that opened this page. */
  parentItem?: string;
}

const ROOT_PAGE: Page = {
  title: 'Search or run a command…',
  sections: [
    {
      id: 'commands',
      label: 'Commands',
      items: [
        { id: 'c-home', title: 'Go to Home' },
        { id: 'c-inbox', title: 'Go to Inbox' },
        {
          id: 'c-theme',
          title: 'Switch theme…',
          children: [
            { id: 'th-system', title: 'System' },
            { id: 'th-light', title: 'Light' },
            { id: 'th-dark', title: 'Dark' },
          ],
        },
        { id: 'c-settings', title: 'Open settings' },
      ],
    },
  ],
};

function SubPagesDemo() {
  const [stack, setStack] = useState<Page[]>([ROOT_PAGE]);
  const [query, setQuery] = useState('');
  const [activeId, setActiveId] = useState<string | null>(null);
  const [picked, setPicked] = useState<Entry | null>(null);
  const page = stack[stack.length - 1] ?? ROOT_PAGE;

  const pick = (entry: Entry) => {
    if (entry.children) {
      setStack((s) => [
        ...s,
        {
          title: entry.title.replace('…', ''),
          parentItem: entry.id,
          sections: [{ id: 'theme', label: 'Theme', items: [...(entry.children ?? [])] }],
        },
      ]);
      setQuery('');
      return;
    }
    setPicked(entry);
  };

  return (
    <div className="p-4">
      <Picked entry={picked} />
      <Frame
        groups={page.sections}
        value={query}
        placeholder={page.title}
        onValueChange={setQuery}
        activeId={activeId}
        onActiveIdChange={setActiveId}
        status={`${String(countOptions(page.sections))} results`}
        onSelect={pick}
        onInputKeyDown={(e) => {
          if (e.key === 'Backspace' && query === '' && stack.length > 1) {
            e.preventDefault();
            // The parent item is the active one again on the page we return to.
            setActiveId(page.parentItem ?? null);
            setStack((s) => s.slice(0, -1));
          }
        }}
      />
    </div>
  );
}

/** Enter on an item with children swaps the list and placeholder; Backspace on empty pops. */
export const SubPages: Story = {
  render: () => <SubPagesDemo />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    await expect(input).toHaveAttribute('placeholder', 'Search or run a command…');
    await waitFor(() => expect(options()).toHaveLength(4));
    await expectComboboxSemantics();

    // Down to "Switch theme…" (the third item) and Enter.
    await press('{ArrowDown}');
    await press('{ArrowDown}');
    await press('{ArrowDown}');
    const parent = await expectActiveIsHighlighted(input);
    await expect(parent).toHaveTextContent('Switch theme…');
    const parentText = parent?.textContent;
    await press('{Enter}');

    await waitFor(() => expect(input).toHaveAttribute('placeholder', 'Switch theme'));
    await waitFor(() =>
      expect(options().map((o) => o.textContent)).toEqual(['System', 'Light', 'Dark']),
    );
    await expect(input).toHaveFocus();
    await expect(input).toHaveValue('');
    await expectComboboxSemantics();
    await press('{ArrowDown}');
    await expectActiveIsHighlighted(input);

    // Backspace on the empty input returns to the parent list, parent item highlighted.
    await press('{Backspace}');
    await waitFor(() => expect(input).toHaveAttribute('placeholder', 'Search or run a command…'));
    await waitFor(() => expect(options()).toHaveLength(4));
    await expect(input).toHaveFocus();
    const restored = await expectActiveIsHighlighted(input);
    await expect(restored?.textContent).toBe(parentText);
    await expectComboboxSemantics();
  },
};

// ---------------------------------------------------------------------------------------------
// Check 4: virtualisation above 50 items
// ---------------------------------------------------------------------------------------------

const BIG: Section[] = Array.from({ length: 5 }, (_, g) => ({
  id: `group-${String(g + 1)}`,
  label: `Group ${String(g + 1)}`,
  items: Array.from({ length: 100 }, (_, i) => {
    const n = g * 100 + i + 1;
    return { id: `item-${String(n)}`, title: `Item ${String(n).padStart(3, '0')}` };
  }),
}));

function VirtualDemo() {
  const [query, setQuery] = useState('');
  const [picked, setPicked] = useState<Entry | null>(null);
  return (
    <div className="p-4">
      <Picked entry={picked} />
      <Frame
        groups={BIG}
        value={query}
        onValueChange={setQuery}
        status="500 results"
        onSelect={setPicked}
      />
    </div>
  );
}

async function expectVirtualWindow(listbox: HTMLElement) {
  const rendered = options();
  await expect(rendered.length).toBeLessThan(60);
  for (const o of rendered) {
    await expect(o.getAttribute('aria-setsize')).toBe('500');
    const pos = Number(o.getAttribute('aria-posinset'));
    await expect(pos).toBeGreaterThanOrEqual(1);
    await expect(o).toHaveTextContent(`Item ${String(pos).padStart(3, '0')}`);
    const group = o.closest('[role="group"]');
    await expect(group).not.toBeNull();
    const labelId = group?.getAttribute('aria-labelledby') ?? '';
    await expect(document.getElementById(labelId)).toHaveTextContent(
      `Group ${String(Math.ceil(pos / 100))}`,
    );
  }
  for (const g of within(listbox).getAllByRole('group')) {
    await expect(g.getAttribute('aria-labelledby')).toBeTruthy();
  }
}

/** 500 items in 5 groups: a small slice in the DOM; ArrowDown walks on and the active option is always rendered. */
export const Virtualized: Story = {
  render: () => <VirtualDemo />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    const { listbox } = await expectComboboxSemantics();
    await expectVirtualWindow(listbox);

    await press('{ArrowDown}');
    const first = await expectActiveIsHighlighted(input);
    await expect(first).toHaveTextContent('Item 001');
    // Walk well past the first window; the active descendant is always a rendered option.
    for (let i = 0; i < 60; i += 1) {
      await press('{ArrowDown}');
      await expectActiveIsHighlighted(input);
    }
    const walked = await expectActiveIsHighlighted(input);
    await expect(walked).toHaveTextContent('Item 061');
    await expect(walked?.getAttribute('aria-posinset')).toBe('61');
    await expectVirtualWindow(listbox);

    // Enter picks the active item.
    await press('{Enter}');
    await waitFor(() =>
      expect(within(document.body).getByTestId('picked')).toHaveTextContent('Picked: Item 061'),
    );
  },
};

/** One End press reaches item 500 (the table of plan 4.13, check 4). */
export const VirtualizedEnd: Story = {
  render: () => <VirtualDemo />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    const { listbox } = await expectComboboxSemantics();
    await press('{ArrowDown}');
    await press('{End}');
    await waitFor(
      async () => {
        const id = input.getAttribute('aria-activedescendant');
        const el = id ? document.getElementById(id) : null;
        await expect(el).not.toBeNull();
        await expect(el?.getAttribute('aria-posinset')).toBe('500');
      },
      { timeout: 2000 },
    );
    const active = await expectActiveIsHighlighted(input);
    await expect(active).toHaveTextContent('Item 500');
    await expectVirtualWindow(listbox);
  },
};

/** From the input, ArrowUp wraps to the last item, which is scrolled into the window. */
export const VirtualizedWrap: Story = {
  render: () => <VirtualDemo />,
  play: async () => {
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    const { listbox } = await expectComboboxSemantics();
    await press('{ArrowUp}');
    await waitFor(
      async () => {
        const id = input.getAttribute('aria-activedescendant');
        const el = id ? document.getElementById(id) : null;
        await expect(el).not.toBeNull();
        await expect(el?.getAttribute('aria-posinset')).toBe('500');
      },
      { timeout: 2000 },
    );
    const active = await expectActiveIsHighlighted(input);
    await expect(active).toHaveTextContent('Item 500');
    await expectVirtualWindow(listbox);
    await press('{ArrowUp}');
    const prev = await expectActiveIsHighlighted(input);
    await expect(prev).toHaveTextContent('Item 499');
  },
};

/** The dialog is top-aligned, 640 px wide, `--r-lg`, with the input focused first. */
export const Layout: Story = {
  render: () => <StabilityDemo />,
  play: async () => {
    const dialog = await body().findByRole('dialog', { name: 'Command palette' });
    await waitFor(() => expect(dialog.getBoundingClientRect().width).toBe(640));
    const box = dialog.getBoundingClientRect();
    await expect(Math.round(box.left + box.width / 2)).toBe(Math.round(window.innerWidth / 2));
    await expect(Math.abs(box.top - window.innerHeight * 0.12)).toBeLessThanOrEqual(2);
    await expect(getComputedStyle(dialog).borderTopLeftRadius).toBe('12px');
    await expect(document.querySelector('[data-slot="dialog-backdrop"]')).not.toBeNull();
    const input = await body().findByRole('combobox');
    await waitFor(() => expect(input).toHaveFocus());
  },
};

function MultipleDemo() {
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(new Set(['nav-home', 'nav-tasks']));
  return (
    <Frame
      groups={[NAV]}
      value={query}
      onValueChange={setQuery}
      multiselectable
      selectedIds={selected}
      onSelect={(entry) => {
        setSelected((previous) => {
          const next = new Set(previous);
          if (next.has(entry.id)) next.delete(entry.id);
          else next.add(entry.id);
          return next;
        });
      }}
    />
  );
}

/** The active descendant moves without changing the multiple selection; Enter toggles it. */
export const MultipleSelection: Story = {
  render: () => <MultipleDemo />,
  play: async () => {
    const { input, listbox } = await expectComboboxSemantics();
    await waitFor(() => expect(input).toHaveFocus());
    await expect(listbox).toHaveAttribute('aria-multiselectable', 'true');
    for (const direction of ['ArrowDown', 'ArrowUp']) {
      for (let i = 0; i < 3; i++) {
        await press(`{${direction}}`);
        await expectActiveIsHighlighted(input);
        await expect(options().map((option) => option.getAttribute('aria-selected'))).toEqual([
          'true',
          'false',
          'true',
        ]);
      }
    }
    await press('{Home}{ArrowDown}{Enter}');
    await expect(options().map((option) => option.getAttribute('aria-selected'))).toEqual([
      'true',
      'true',
      'true',
    ]);
  },
};
