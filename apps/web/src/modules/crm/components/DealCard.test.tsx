import { render as renderView, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactElement } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { BoardStoryProvider, storyCard, storyNow, storyUnit, storyZone } from './board-story';
import { DealCard } from './DealCard';

const render = (ui: ReactElement) => renderView(ui, { wrapper: BoardStoryProvider });
const clock = { now: storyNow, zone: storyZone, unit: storyUnit };

describe('DealCard (CRM-FR-03)', () => {
  it('shows the name, the owner by name, the size with its value and the use cases', async () => {
    render(<DealCard card={storyCard({ use_cases: ['Sales', 'Marketing'] })} {...clock} />);
    expect(screen.getByRole('group', { name: 'Kestrel Robotics' })).toBeInTheDocument();
    expect(screen.getByText('60 seats · $3,600/mo')).toBeInTheDocument();
    expect(screen.getByText('Sales, Marketing')).toBeInTheDocument();
    const owner = await screen.findByRole('img', { name: 'Maya Lind' });
    expect(owner).toBeInTheDocument();
    // Names, never raw ids.
    expect(screen.queryByText(/person-1|D-1|C-1/)).toBeNull();
  });

  it('says "Size unknown" without a seat count, and "–" for an unassigned deal', () => {
    render(
      <DealCard card={storyCard({ seats: null, value_cents: null, owner_id: null })} {...clock} />,
    );
    expect(screen.getByText('Size unknown')).toBeInTheDocument();
    expect(screen.getByTitle('Unassigned')).toHaveTextContent('–');
    expect(screen.queryByText(/seats/)).toBeNull();
  });

  it('prices a manual value as is (a deal with a value but no seat count)', () => {
    render(<DealCard card={storyCard({ seats: null, value_cents: 500_000 })} {...clock} />);
    expect(screen.getByText('$5,000/mo')).toBeInTheDocument();
    expect(screen.queryByText('Size unknown')).toBeNull();
  });

  it('writes the unit from the pipeline, not from the card (copy follows the supplied label)', () => {
    const { rerender } = render(
      <DealCard card={storyCard({ seats: 1, value_cents: 8000 })} {...clock} />,
    );
    expect(screen.getByText('1 seat · $80/mo')).toBeInTheDocument();
    rerender(
      <DealCard
        card={storyCard({ seats: 12, value_cents: 72_000 })}
        {...clock}
        unit={{ singular: 'licence', plural: 'licences' }}
      />,
    );
    expect(screen.getByText('12 licences · $720/mo')).toBeInTheDocument();
    expect(screen.queryByText(/seat/)).toBeNull();
    // Without a unit there is no basis at all, only the value.
    rerender(<DealCard card={storyCard({ seats: 12, value_cents: 72_000 })} now={storyNow} />);
    expect(screen.getByText('$720/mo')).toBeInTheDocument();
  });

  it('counts the basis from the quantity the value was evaluated at, not the seat count', () => {
    render(
      <DealCard
        card={storyCard({
          seats: 60,
          effective_quantity: 220,
          value_cents: 1_320_000,
        })}
        now={storyNow}
        unit={{ singular: 'employee', plural: 'employees' }}
      />,
    );
    expect(screen.getByText('220 employees · $13,200/mo')).toBeInTheDocument();
    expect(screen.queryByText(/60 employees/)).toBeNull();
  });

  it('writes the value in the pipeline currency', () => {
    render(
      <DealCard card={storyCard({ seats: 60, value_cents: 330_000 })} {...clock} currency="EUR" />,
    );
    expect(screen.getByText('60 seats · €3,300/mo')).toBeInTheDocument();
  });

  it('marks a value typed over its price and says what the price gives', () => {
    render(
      <DealCard
        card={storyCard({
          value_cents: 200_000,
          value_overridden: true,
          computed_value_cents: 360_000,
        })}
        {...clock}
      />,
    );
    const mark = screen.getByTitle('Overridden. The price gives $3,600/mo.');
    expect(mark).toHaveTextContent('$2,000/mo');
    expect(screen.getByText(/^60 seats ·/)).toBeInTheDocument();
  });

  it('shows a one-time amount as one-time, never as a monthly figure', () => {
    render(
      <DealCard
        card={storyCard({ seats: null, value_cents: null, value_one_time_cents: 250_000 })}
        {...clock}
      />,
    );
    expect(screen.getByText('$2,500 one-time')).toBeInTheDocument();
    expect(screen.queryByText(/\/mo/)).toBeNull();
  });

  it('names the plan when the price bills one unit, not a count', () => {
    render(
      <DealCard
        card={storyCard({
          value_cents: 149_900,
          price: {
            price_id: 'price_business',
            product_id: 'prod_plans',
            product_name: 'Acme plans',
            nickname: 'Business, monthly',
            quantity_one: true,
            active_in_stripe: true,
            billing_scheme: 'per_unit',
            currency: 'USD',
            price_type: 'recurring',
            interval: 'month',
            interval_count: 1,
            snapshotted_at: '2026-10-01T00:00:00.000Z',
          },
        })}
        {...clock}
      />,
    );
    expect(screen.getByText('Business, monthly · $1,499/mo')).toBeInTheDocument();
  });

  it('writes the next action with its day; red when due today or overdue, "overdue," when past', () => {
    const { rerender } = render(<DealCard card={storyCard()} {...clock} />);
    const upcoming = screen.getByText('Meeting · Tomorrow');
    expect(upcoming).not.toHaveClass('text-bad-ink');
    rerender(
      <DealCard
        card={storyCard({
          next_action: { kind: 'follow_up', due: '2026-10-20', suggested: false, task_key: 'T-1' },
        })}
        {...clock}
      />,
    );
    expect(screen.getByText('Follow-up · Today')).toHaveClass('text-bad-ink');
    rerender(
      <DealCard
        card={storyCard({
          next_action: { kind: 'follow_up', due: '2026-10-18', suggested: false, task_key: 'T-1' },
        })}
        {...clock}
      />,
    );
    expect(screen.getByText('Follow-up · overdue, Sun, Oct 18')).toHaveClass('text-bad-ink');
  });

  it('marks a suggested next action', () => {
    render(
      <DealCard
        card={storyCard({
          next_action: { kind: 'meeting', due: '2026-10-22', suggested: true, task_key: 'T-9' },
        })}
        {...clock}
      />,
    );
    expect(screen.getByText('Meeting · Thu, Oct 22')).toBeInTheDocument();
    expect(screen.getByText('suggested')).toBeInTheDocument();
  });

  it('shows the badge text the server sends, the days in stage, and the meeting and task counts', () => {
    render(
      <DealCard card={storyCard({ existing_customer: true, customer_badge: 'Acme' })} {...clock} />,
    );
    expect(screen.getByText('Acme')).toBeInTheDocument();
    expect(screen.getByText('3d')).toHaveAttribute('title', 'In this stage for 3 days');
    expect(screen.getByLabelText('1 meeting')).toHaveTextContent('1');
    expect(screen.getByLabelText('2 tasks')).toHaveTextContent('2');
  });

  it('falls back to "Customer" for an existing customer without a badge', () => {
    render(
      <DealCard card={storyCard({ existing_customer: true, customer_badge: null })} {...clock} />,
    );
    expect(screen.getByText('Customer')).toBeInTheDocument();
  });

  it('leaves out the badge, and the counts that are zero', () => {
    render(<DealCard card={storyCard({ meeting_count: 0, task_count: 0 })} {...clock} />);
    expect(screen.queryByText('Customer')).toBeNull();
    expect(screen.queryByLabelText(/meeting|task/)).toBeNull();
  });

  it('on a lost card shows the reason or "Not recorded", no next action and no days', () => {
    const lost = storyCard({
      stage: 'lost',
      status: 'lost',
      closed_at: '2026-10-19T09:00:00.000Z',
      value_cents: null,
      lost_reason: 'Building in-house',
    });
    const { rerender } = render(<DealCard card={lost} {...clock} />);
    expect(screen.getByText('Building in-house')).toBeInTheDocument();
    expect(screen.queryByText(/Meeting ·/)).toBeNull();
    expect(screen.queryByText(/\dd$/)).toBeNull();
    rerender(<DealCard card={{ ...lost, lost_reason: null }} {...clock} />);
    expect(screen.getByText('Not recorded')).toBeInTheDocument();
  });

  it('opens from the name and reports focus for the keyboard map', async () => {
    const onOpen = vi.fn();
    const onActivate = vi.fn();
    render(
      <DealCard
        card={storyCard()}
        {...clock}
        onOpen={onOpen}
        onActivate={onActivate}
        active={false}
        id="crm-card-D-1"
      />,
    );
    const group = screen.getByRole('group', { name: 'Kestrel Robotics' });
    expect(group).toHaveAttribute('tabindex', '-1');
    expect(group).toHaveAttribute('id', 'crm-card-D-1');
    group.focus();
    expect(onActivate).toHaveBeenCalled();
    await userEvent.click(within(group).getByRole('button', { name: 'Kestrel Robotics' }));
    expect(onOpen).toHaveBeenCalledWith(expect.objectContaining({ deal: 'D-1' }));
    await waitFor(() => {
      expect(screen.getByRole('img', { name: 'Maya Lind' })).toBeInTheDocument();
    });
  });

  it('shows no pointer cursor and no underline on the name', () => {
    render(<DealCard card={storyCard()} {...clock} onOpen={vi.fn()} />);
    const name = screen.getByRole('button', { name: 'Kestrel Robotics' });
    expect(name).toHaveClass('cursor-default');
    expect(name.className).not.toMatch(/underline|cursor-pointer/);
  });
});
