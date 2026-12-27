import {
  fireEvent,
  render as renderView,
  screen,
  within,
  type RenderOptions,
} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { BoardStoryProvider, storyOwner } from '../board-story';
import {
  CompanyPicker,
  DEAL_PROPERTY_HINTS,
  DEAL_PROPERTY_ICONS,
  DealPropertyPopover,
  dealPropertyLabel,
  NextActionPicker,
  OwnerPicker,
  StagePicker,
} from './index';

const companies = [
  { key: 'C-1', name: 'Kestrel Robotics', primary_domain: 'kestrel.example' },
  { key: 'C-2', name: 'Harbor Freight Labs', primary_domain: null },
];

vi.mock('../../api', () => ({
  companyRowsQuery: (params: { q?: string }) => ({
    queryKey: ['crm', 'company-rows', params],
    queryFn: () =>
      Promise.resolve({
        items: companies.filter((c) =>
          c.name.toLowerCase().includes((params.q ?? '').toLowerCase()),
        ),
      }),
  }),
}));

const stages = [
  { key: 'inbound', name: 'Inbound', kind: 'open' as const },
  { key: 'demo', name: 'Demo', kind: 'open' as const },
  { key: 'won', name: 'Won', kind: 'won' as const },
  { key: 'lost', name: 'Lost', kind: 'lost' as const },
];

function render(ui: ReactNode, options?: RenderOptions) {
  return renderView(ui, { wrapper: BoardStoryProvider, ...options });
}
const filter = (name: string) => screen.getByRole('combobox', { name });

describe('deal property meta', () => {
  it('has an icon and a label for every property and hints only for working shortcuts', () => {
    expect(Object.keys(DEAL_PROPERTY_ICONS).sort()).toEqual(
      ['Company', 'NextAction', 'Owner', 'Stage'].sort(),
    );
    expect(DEAL_PROPERTY_HINTS).toEqual({ Stage: 'S', Owner: 'A', NextAction: 'N' });
    expect(dealPropertyLabel('NextAction')).toBe('Next action');
  });
});

describe('StagePicker', () => {
  it('lists the stages by name, checks the current one and numbers them', () => {
    render(<StagePicker stages={stages} current="demo" onPick={vi.fn()} />);
    const demo = screen.getByRole('option', { name: 'Demo' });
    expect(demo).toHaveAttribute('aria-selected', 'true');
    expect(demo).toHaveAttribute('aria-keyshortcuts', '2');
    expect(screen.getByRole('option', { name: 'Inbound' })).toHaveAttribute(
      'aria-selected',
      'false',
    );
    expect(screen.getAllByRole('option')).toHaveLength(4);
  });

  it('filters, picks by click and by digit key', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(<StagePicker stages={stages} current="inbound" onPick={onPick} focusOnOpen />);
    await user.type(filter('Change stage to…'), 'lo');
    expect(screen.getAllByRole('option')).toHaveLength(1);
    expect(screen.getByRole('option', { name: /^Lost/ })).toBeInTheDocument();
    await user.click(screen.getByRole('option', { name: 'Lost' }));
    expect(onPick).toHaveBeenLastCalledWith('lost');
    await user.clear(filter('Change stage to…'));
    await user.keyboard('3');
    expect(onPick).toHaveBeenLastCalledWith('won');
  });

  it('checks nothing without a current stage', () => {
    render(<StagePicker stages={stages} current={undefined} onPick={vi.fn()} />);
    expect(screen.queryAllByRole('option', { selected: true })).toHaveLength(0);
  });
});

describe('OwnerPicker', () => {
  it('puts Unassigned first, shows names never ids and checks the owner', async () => {
    render(
      <OwnerPicker
        ownerId={storyOwner.id}
        knownPeople={[{ id: storyOwner.id }]}
        onPick={vi.fn()}
      />,
    );
    const options = await screen.findAllByRole('option');
    expect(options[0]).toHaveTextContent('Unassigned');
    expect(await screen.findByRole('option', { name: 'Maya Lind' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(screen.queryByText(/person-1/)).toBeNull();
  });

  it('checks Unassigned when there is no owner and picks null for it', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(<OwnerPicker ownerId={null} knownPeople={[{ id: storyOwner.id }]} onPick={onPick} />);
    expect(screen.getByRole('option', { name: 'Unassigned' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await user.click(screen.getByRole('option', { name: 'Unassigned' }));
    expect(onPick).toHaveBeenCalledWith(null);
  });

  it('filters by name and picks the person id', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(<OwnerPicker ownerId={null} knownPeople={[{ id: storyOwner.id }]} onPick={onPick} />);
    await screen.findByRole('option', { name: 'Maya Lind' });
    await user.type(filter('Change owner to…'), 'maya');
    expect(screen.getAllByRole('option')).toHaveLength(1);
    await user.click(screen.getByRole('option', { name: 'Maya Lind' }));
    expect(onPick).toHaveBeenCalledWith(storyOwner.id);
  });
});

describe('NextActionPicker', () => {
  it('offers the six kind and day choices and no "Mark done" without a current action', () => {
    render(<NextActionPicker hasCurrent={false} onPick={vi.fn()} />);
    expect(screen.getAllByRole('option').map((o) => o.textContent)).toEqual([
      'Follow-up · Tomorrow',
      'Follow-up · In 3 days',
      'Follow-up · Next week',
      'Meeting · Tomorrow',
      'Meeting · In 3 days',
      'Meeting · Next week',
    ]);
  });

  it('adds "Mark done" when an action exists and reports it', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(<NextActionPicker hasCurrent onPick={onPick} />);
    await user.click(screen.getByRole('option', { name: 'Mark done' }));
    expect(onPick).toHaveBeenCalledWith('done');
  });

  it('reports the kind and the day counted from today', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(<NextActionPicker hasCurrent={false} today="2026-10-20" onPick={onPick} />);
    await user.click(screen.getByRole('option', { name: 'Meeting · In 3 days' }));
    expect(onPick).toHaveBeenLastCalledWith({ kind: 'meeting', due: '2026-10-23' });
    await user.click(screen.getByRole('option', { name: 'Follow-up · Next week' }));
    expect(onPick).toHaveBeenLastCalledWith({ kind: 'follow_up', due: '2026-10-27' });
  });
});

describe('NextActionPicker custom date', () => {
  it('offers "Pick a date…" only when allowed, and reports a kind and the day', async () => {
    const user = userEvent.setup();
    const { unmount } = render(<NextActionPicker hasCurrent={false} onPick={vi.fn()} />);
    expect(screen.queryByRole('option', { name: 'Pick a date…' })).toBeNull();
    unmount();
    const onPick = vi.fn();
    render(<NextActionPicker hasCurrent={false} allowCustom today="2026-10-20" onPick={onPick} />);
    await user.click(screen.getByRole('option', { name: 'Pick a date…' }));
    const form = screen.getByRole('form', { name: 'Pick a date' });
    expect(within(form).getByRole('button', { name: 'Set' })).toBeDisabled();
    await user.click(within(form).getByRole('radio', { name: 'Meeting' }));
    fireEvent.change(within(form).getByLabelText('Date'), { target: { value: '2026-12-31' } });
    await user.click(within(form).getByRole('button', { name: 'Set' }));
    expect(onPick).toHaveBeenCalledWith({ kind: 'meeting', due: '2026-12-31' });
  });

  it('goes back to the list', async () => {
    const user = userEvent.setup();
    render(<NextActionPicker hasCurrent={false} allowCustom onPick={vi.fn()} />);
    await user.click(screen.getByRole('option', { name: 'Pick a date…' }));
    await user.click(screen.getByRole('button', { name: 'Back' }));
    expect(screen.getByRole('option', { name: 'Follow-up · Tomorrow' })).toBeVisible();
  });
});

describe('CompanyPicker', () => {
  it('lists companies by name, checks the value and filters through the query', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(<CompanyPicker value="C-2" onPick={onPick} />);
    expect(await screen.findByRole('option', { name: 'Harbor Freight Labs' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(screen.queryByText('C-1')).toBeNull();
    await user.type(filter('Find company…'), 'kes');
    await vi.waitFor(() => {
      expect(screen.getAllByRole('option')).toHaveLength(1);
    });
    await user.click(screen.getByRole('option', { name: 'Kestrel Robotics' }));
    expect(onPick).toHaveBeenCalledWith('C-1');
  });
});

describe('DealPropertyPopover', () => {
  it('opens the stage list from its trigger, reports the pick and closes', async () => {
    const user = userEvent.setup();
    const onPick = vi.fn();
    render(
      <DealPropertyPopover property="Stage" stages={stages} current="inbound" onPick={onPick}>
        <button type="button">Inbound</button>
      </DealPropertyPopover>,
    );
    await user.click(screen.getByRole('button', { name: 'Inbound' }));
    const dialog = await screen.findByRole('dialog', { name: 'Stage' });
    await user.click(within(dialog).getByRole('option', { name: 'Demo' }));
    expect(onPick).toHaveBeenCalledWith('demo');
    await vi.waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Stage' })).toBeNull();
    });
  });

  it('closes on Escape from the filter', async () => {
    const user = userEvent.setup();
    render(
      <DealPropertyPopover property="NextAction" hasCurrent={false} onPick={vi.fn()}>
        <button type="button">Next action</button>
      </DealPropertyPopover>,
    );
    await user.click(screen.getByRole('button', { name: 'Next action' }));
    await screen.findByRole('dialog', { name: 'Next action' });
    await user.keyboard('{Escape}');
    await vi.waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Next action' })).toBeNull();
    });
  });
});
