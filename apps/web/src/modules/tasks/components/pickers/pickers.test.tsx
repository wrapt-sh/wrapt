import {
  fireEvent,
  render as renderView,
  screen,
  within,
  type RenderOptions,
} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import type { TaskSummary } from '../../types';
import { storyRows, storyTypes, storyViewer } from '../story-data';
import { storyTeammate, TaskPeopleProvider } from '../story-people';
import { AssigneeList } from './AssigneeList';
import { DuePicker } from './DuePicker';
import { dueChoices, nextMonday } from './due-options';
import type { ApplyProperty } from './picker-types';
import { PriorityPicker } from './PriorityPicker';
import { PROPERTY_HINTS, PROPERTY_ICONS, propertyLabel } from './property-meta';
import { PropertyPopover } from './PropertyPopover';
import { StatusPicker } from './StatusPicker';
import { TagsPicker } from './TagsPicker';
import { TypePicker } from './TypePicker';

const catalog = [
  { id: 'label-1', name: 'Product', color: '#3b82f6' },
  { id: 'label-2', name: 'Backend', color: '#10b981' },
];
const base = storyRows[0] as TaskSummary;
const pickerTypes = [
  ...storyTypes,
  { ...(storyTypes[0] as (typeof storyTypes)[number]), key: 'research', label: 'Research' },
  {
    ...(storyTypes[0] as (typeof storyTypes)[number]),
    key: 'old',
    label: 'Old',
    archived_at: '2026-01-01T00:00:00Z',
  },
];
const full = { ...base, description_rev: 1, custom: {} } as unknown as TaskSummary;

vi.mock('../../api', () => ({
  typesQuery: () => ({ queryKey: ['t', 'types'], queryFn: () => Promise.resolve(pickerTypes) }),
  labelsQuery: () => ({ queryKey: ['t', 'labels'], queryFn: () => Promise.resolve(catalog) }),
  taskQuery: (key: string) => ({
    queryKey: ['t', 'task', key],
    queryFn: () => Promise.resolve(full),
  }),
}));

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: TaskPeopleProvider, ...options });
}
const filter = (name: string) => screen.getByRole('combobox', { name });

describe('property meta', () => {
  it('has an icon and a label for every property and hints only for working shortcuts', () => {
    expect(Object.keys(PROPERTY_ICONS).sort()).toEqual(
      ['Assignee', 'Due', 'Parent', 'Priority', 'Status', 'Tags', 'Type'].sort(),
    );
    expect(PROPERTY_HINTS).toMatchObject({ Status: 'S', Priority: 'P', Tags: 'L', Parent: '⇧P' });
    expect(propertyLabel('Due')).toBe('Due date');
  });
});

describe('StatusPicker', () => {
  let onApply: Mock<ApplyProperty>;
  beforeEach(() => {
    onApply = vi.fn<ApplyProperty>();
  });

  it('lists every status but Suggested and applies the choice, clearing the reason', async () => {
    const user = userEvent.setup();
    render(<StatusPicker task={base} onApply={onApply} />);
    expect(screen.getAllByRole('option')).toHaveLength(6);
    expect(screen.queryByRole('option', { name: /Suggested/ })).toBeNull();
    expect(screen.getByRole('option', { name: /To do/ })).toHaveAttribute('aria-selected', 'true');
    await user.click(screen.getByRole('option', { name: /In progress/ }));
    expect(onApply).toHaveBeenCalledWith({ status: 'in_progress', cancel_reason: null });
  });

  it('asks for a reason before canceling a full task and can go back', async () => {
    const user = userEvent.setup();
    render(<StatusPicker task={full} onApply={onApply} />);
    await user.click(screen.getByRole('option', { name: /Canceled/ }));
    expect(onApply).not.toHaveBeenCalled();
    expect(filter('Why was this task canceled…')).toBeInTheDocument();
    await user.keyboard('{ArrowLeft}');
    expect(filter('Change status to…')).toBeInTheDocument();
    await user.click(screen.getByRole('option', { name: /Canceled/ }));
    await user.click(screen.getByRole('option', { name: "Won't do" }));
    expect(onApply).toHaveBeenCalledWith({ status: 'canceled', cancel_reason: 'wont_do' });
  });

  it('loads the full task for the reasons when given a summary', async () => {
    const user = userEvent.setup();
    render(<StatusPicker task={base} onApply={onApply} />);
    await user.click(screen.getByRole('option', { name: /Canceled/ }));
    await user.click(await screen.findByRole('option', { name: 'Duplicate' }));
    expect(onApply).toHaveBeenCalledWith({ status: 'canceled', cancel_reason: 'duplicate' });
  });

  it('points suggested tasks to their panel', () => {
    render(<StatusPicker task={{ ...base, status: 'suggested' }} onApply={onApply} />);
    expect(screen.getByText(/Accept or dismiss/)).toBeInTheDocument();
    expect(screen.queryByRole('combobox')).toBeNull();
  });
});

describe('PriorityPicker', () => {
  it.each([
    ['0', 'none'],
    ['1', 'urgent'],
    ['2', 'high'],
    ['3', 'medium'],
    ['4', 'low'],
  ])('digit %s sets %s', async (digit, priority) => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<PriorityPicker task={base} onApply={onApply} focusOnOpen />);
    await user.keyboard(digit);
    expect(onApply).toHaveBeenCalledWith({ priority });
  });

  it('shows names, numbers and a check on the current priority', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<PriorityPicker task={base} onApply={onApply} />);
    const options = screen.getAllByRole('option');
    // The glyph carries the name as text too, so each option holds its name and ends in its number.
    ['No priority', 'Urgent', 'High', 'Medium', 'Low'].forEach((name, number) => {
      expect(options[number]?.textContent).toContain(name);
      expect(options[number]?.textContent.endsWith(String(number))).toBe(true);
    });
    expect(options).toHaveLength(5);
    expect(screen.getByRole('option', { name: /High/ })).toHaveAttribute('aria-selected', 'true');
    await user.click(screen.getByRole('option', { name: /Low/ }));
    expect(onApply).toHaveBeenCalledWith({ priority: 'low' });
  });
});

describe('AssigneeList', () => {
  it('puts No assignee first and applies null, the viewer or a teammate', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(
      <AssigneeList
        task={{ assignee_id: storyViewer.id }}
        viewer={storyViewer}
        knownPeople={[{ id: storyTeammate.id }]}
        onApply={onApply}
      />,
    );
    const options = screen.getAllByRole('option');
    expect(options[0]).toHaveTextContent('No assignee');
    expect(screen.getByRole('option', { name: /Me/ })).toHaveAttribute('aria-selected', 'true');
    await user.click(screen.getByRole('option', { name: /No assignee/ }));
    expect(onApply).toHaveBeenLastCalledWith({ assignee_id: null });
    await user.click(screen.getByRole('option', { name: /Me/ }));
    expect(onApply).toHaveBeenLastCalledWith({ assignee_id: storyViewer.id });
    await user.click(await screen.findByRole('option', { name: storyTeammate.display_name }));
    expect(onApply).toHaveBeenLastCalledWith({ assignee_id: storyTeammate.id });
  });

  it('finds the viewer by name', async () => {
    const user = userEvent.setup();
    render(<AssigneeList task={{ assignee_id: null }} viewer={storyViewer} onApply={vi.fn()} />);
    await user.type(filter('Assign to…'), 'maya');
    expect(screen.getByRole('option', { name: /Me/ })).toBeInTheDocument();
  });
});

describe('TagsPicker', () => {
  it('toggles tags on and off, applying each time with the dialog picker fields and body', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<TagsPicker task={{ labels: catalog.slice(0, 1) }} onApply={onApply} />);
    expect(screen.getByRole('listbox')).toHaveAttribute('aria-multiselectable', 'true');
    await user.click(await screen.findByRole('option', { name: /Backend/ }));
    expect(onApply).toHaveBeenLastCalledWith(
      { labels: [catalog[0], catalog[1]] },
      { labels: ['Product', 'Backend'] },
    );
    await user.click(screen.getByRole('option', { name: /Product/ }));
    expect(onApply).toHaveBeenLastCalledWith({ labels: [catalog[1]] }, { labels: ['Backend'] });
  });

  it('offers to create a tag when the text matches none, and not when it matches one', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<TagsPicker task={{ labels: [] }} onApply={onApply} />);
    await screen.findByRole('option', { name: /Backend/ });
    await user.type(filter('Change tags…'), 'backend');
    expect(screen.queryByRole('option', { name: /Create tag/ })).toBeNull();
    await user.clear(filter('Change tags…'));
    await user.type(filter('Change tags…'), 'Urgent fix');
    await user.click(screen.getByRole('option', { name: 'Create tag "Urgent fix"' }));
    expect(onApply).toHaveBeenCalledWith(
      { labels: [{ id: 'pending:Urgent fix', name: 'Urgent fix', color: 'var(--s1)' }] },
      { labels: ['Urgent fix'] },
    );
    expect(filter('Change tags…')).toHaveValue('');
  });

  it('hides creation when the member may not create tags', async () => {
    const user = userEvent.setup();
    render(<TagsPicker task={{ labels: [] }} canCreate={false} onApply={vi.fn()} />);
    await user.type(filter('Change tags…'), 'Brand new');
    expect(screen.queryByRole('option', { name: /Create tag/ })).toBeNull();
  });
});

describe('TypePicker', () => {
  it('lists the non-archived types and applies the key', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<TypePicker task={{ type: 'dev' }} onApply={onApply} />);
    const live = pickerTypes.filter((t) => !t.archived_at);
    const options = await screen.findAllByRole('option');
    expect(options).toHaveLength(live.length);
    const other = live.find((t) => t.key !== 'dev');
    if (!other) throw new Error('story types need a second live type');
    await user.click(
      within(screen.getByRole('listbox')).getByRole('option', { name: other.label }),
    );
    expect(onApply).toHaveBeenCalledWith({ type: other.key });
  });
});

describe('due options', () => {
  it('computes next Monday strictly after the day', () => {
    expect(nextMonday('2026-11-01')).toBe('2026-11-02'); // Sunday
    expect(nextMonday('2026-11-02')).toBe('2026-11-09'); // Monday
    expect(nextMonday('2026-11-07')).toBe('2026-11-09'); // Saturday
  });

  it('uses the viewer zone for today', () => {
    const now = new Date('2026-10-31T23:30:00Z');
    expect(dueChoices(now, 'UTC')[0]?.date).toBe('2026-10-31');
    expect(dueChoices(now, 'Europe/Belgrade').map((c) => c.date)).toEqual([
      '2026-11-01',
      '2026-11-02',
      '2026-11-02',
      '2026-11-08',
      null,
    ]);
  });
});

describe('DuePicker', () => {
  const now = new Date('2026-10-28T12:00:00Z'); // Wednesday
  it.each([
    ['Today', '2026-10-28'],
    ['Tomorrow', '2026-10-29'],
    ['Next Monday', '2026-11-02'],
    ['In one week', '2026-11-04'],
    ['No due date', null],
  ])('%s sets %s', async (label, date) => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<DuePicker task={{ due_date: null }} zone="UTC" now={now} onApply={onApply} />);
    await user.click(screen.getByRole('option', { name: new RegExp(label) }));
    expect(onApply).toHaveBeenCalledWith({ due_date: date });
  });

  it('checks the matching quick option', () => {
    render(<DuePicker task={{ due_date: '2026-10-29' }} zone="UTC" now={now} onApply={vi.fn()} />);
    expect(screen.getByRole('option', { name: /Tomorrow/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
  });

  it('picks any day from the calendar and goes back', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(<DuePicker task={{ due_date: null }} zone="UTC" now={now} onApply={onApply} />);
    await user.click(screen.getByRole('option', { name: /Pick a date/ }));
    await user.click(screen.getByRole('button', { name: /^Back$/ }));
    expect(screen.getByRole('option', { name: /Pick a date/ })).toBeInTheDocument();
    await user.click(screen.getByRole('option', { name: /Pick a date/ }));
    await user.click(screen.getByRole('button', { name: 'October 15, 2026' }));
    expect(onApply).toHaveBeenCalledWith({ due_date: '2026-10-15' });
  });
});

describe('DuePicker calendar keys', () => {
  it('keeps arrow keys inside the calendar, away from an enclosing submenu', async () => {
    const user = userEvent.setup();
    const outer = vi.fn<(key: string) => void>();
    const now = new Date('2026-10-20T12:00:00Z');
    render(
      <div
        role="presentation"
        onKeyDown={(event) => {
          outer(event.key);
        }}
      >
        <DuePicker task={{ due_date: null }} zone="UTC" now={now} onApply={vi.fn()} />
      </div>,
    );
    await user.click(screen.getByRole('option', { name: /Pick a date/ }));
    const day = screen.getByRole('button', { name: 'October 15, 2026' });
    fireEvent.keyDown(day, { key: 'ArrowLeft' });
    expect(outer).not.toHaveBeenCalled();
    fireEvent.keyDown(day, { key: 'Escape' });
    expect(outer).toHaveBeenCalledWith('Escape');
  });
});

describe('PropertyPopover', () => {
  it('opens on the trigger and closes after a single-value pick', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(
      <PropertyPopover property="Priority" task={base} viewer={storyViewer} onApply={onApply}>
        <button type="button">Priority chip</button>
      </PropertyPopover>,
    );
    expect(screen.queryByRole('listbox')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Priority chip' }));
    expect(await screen.findByRole('listbox')).toBeInTheDocument();
    expect(filter('Change priority to…')).toHaveFocus();
    await user.click(screen.getByRole('option', { name: /Urgent/ }));
    expect(onApply).toHaveBeenCalledWith({ priority: 'urgent' });
    await vi.waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
  });

  it('stays open for tag toggles and closes on Escape', async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    const onOpenChange = vi.fn();
    render(
      <PropertyPopover
        property="Tags"
        task={base}
        viewer={storyViewer}
        onApply={onApply}
        onOpenChange={onOpenChange}
      >
        <button type="button">Tags chip</button>
      </PropertyPopover>,
    );
    await user.click(screen.getByRole('button', { name: 'Tags chip' }));
    await user.click(await screen.findByRole('option', { name: /Backend/ }));
    expect(onApply).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('listbox')).toBeInTheDocument();
    await user.keyboard('{Escape}');
    await vi.waitFor(() => {
      expect(screen.queryByRole('listbox')).toBeNull();
    });
    expect(onOpenChange).toHaveBeenLastCalledWith(false);
  });
});
