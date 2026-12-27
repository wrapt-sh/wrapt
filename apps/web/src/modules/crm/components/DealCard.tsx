import { cn, Icon, Pill } from '@wrapt/ui';
import { Pencil, SquareCheck, Video } from 'lucide-react';
import { PersonAvatar, usePerson, usePluginEnabled } from '@/shell/sdk';
import type { DealCard as Card } from '../types';
import {
  calendarDate,
  daysInStage,
  nextActionText,
  revenueMeta,
  sizeText,
  valueLine,
  type UnitLabel,
} from './deal-card-format';
import { SIGNAL_SOURCE } from './signal-source';

/** The mockup's small property box (`.prop`). */
const PROP =
  'inline-flex h-5 min-w-5 items-center justify-center gap-1 rounded-[5px] px-1 text-xs whitespace-nowrap text-fg-2 inset-ring-1 inset-ring-line-2';

/** The deal owner's avatar with the person's name as its accessible name; "–" when unassigned. */
export function Owner({ ownerId }: { ownerId: string | null | undefined }) {
  const { person, isLoading, isError } = usePerson(ownerId);
  if (!ownerId)
    return (
      <span
        title="Unassigned"
        className="inline-grid size-5 shrink-0 place-items-center rounded-full bg-sunken text-[8.5px] font-semibold text-fg-2 inset-ring-1 inset-ring-line-2"
      >
        –
      </span>
    );
  const name = isError
    ? 'Name unavailable'
    : person
      ? person.display_name
      : isLoading
        ? 'Loading name'
        : 'Unknown person';
  return (
    <span role="img" aria-label={name} title={name} className="inline-flex size-5 shrink-0">
      <PersonAvatar userId={ownerId} size="sm" />
    </span>
  );
}

/** The mockup's `.kcard .sig`: a dot, the source icon and the text of the newest new signal. */
function SignalLine({ signal }: { signal: NonNullable<Card['signal']> }) {
  const { icon } = SIGNAL_SOURCE[signal.source];
  return (
    <div className="sig flex items-center gap-1.5 text-[11.5px] text-fg-2">
      <span className="dot size-[7px] flex-none rounded-full bg-s2" aria-hidden />
      <Icon
        icon={icon}
        size={14}
        className="flex-none"
        data-testid={`signal-icon-${signal.source}`}
      />
      <span className="min-w-0">{signal.text}</span>
    </div>
  );
}

/**
 * The size and value line (mockup `crmValueLine`): "60 seats · $3,600/mo". The unit word is
 * the pipeline's (`pricing.unit_label`), the currency is the pipeline's. A value typed over the
 * price carries the mark (a pencil) and says what the price gives.
 */
function ValueText({ card, unit, currency }: { card: Card; unit?: UnitLabel; currency?: string }) {
  const line = valueLine(card, unit, currency);
  if (!line.overridden || line.amount === null)
    return <span>{sizeText(card, unit, currency)}</span>;
  return (
    <span>
      {line.basis ? `${line.basis} · ` : null}
      <span
        className="inline-flex items-center gap-0.75 text-accent-ink"
        title={`Overridden. The price gives ${line.computed}.`}
      >
        <Icon icon={Pencil} size={11} />
        {line.amount}
      </span>
    </span>
  );
}

export interface DealCardProps {
  card: Card;
  /** The counted unit's wording from the pipeline's pricing rule; without it the line has no unit. */
  unit?: UnitLabel | undefined;
  /** The pipeline's currency (ISO 4217). */
  currency?: string | undefined;
  /** The instant "today" and the days in stage count from. */
  now?: Date;
  /** The viewer's time zone; the next action's day is read in it. */
  zone?: string;
  onOpen?: ((card: Card) => void) | undefined;
  /** Roving focus of the keyboard map: the active card is the tab stop. */
  active?: boolean | undefined;
  id?: string | undefined;
  onActivate?: (() => void) | undefined;
}

const viewerZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone;

/**
 * The `kcard` of the board (mockup `vCrm` `card`, CRM-FR-03): name and owner; size and value,
 * use cases, customer and days-in-stage badges; the next action (red when due or overdue) with
 * the meeting and task counts, or the lost reason. Only names are shown, never ids.
 */
export function DealCard({
  card,
  unit,
  currency,
  now = new Date(),
  zone = viewerZone(),
  onOpen,
  active,
  id,
  onActivate,
}: DealCardProps) {
  const meetings = usePluginEnabled('meetings');
  const tasks = usePluginEnabled('tasks');
  const open = card.status === 'open';
  const lost = card.status === 'lost';
  const today = calendarDate(now, zone);
  const next = tasks && open && card.next_action ? nextActionText(card.next_action, today) : null;
  const days = open ? daysInStage(card, now) : null;
  const isCustomer = Boolean(card.existing_customer);
  const counts = [
    meetings && card.meeting_count > 0
      ? {
          icon: Video,
          n: card.meeting_count,
          label: `${String(card.meeting_count)} ${card.meeting_count === 1 ? 'meeting' : 'meetings'}`,
        }
      : null,
    tasks && card.task_count > 0
      ? {
          icon: SquareCheck,
          n: card.task_count,
          label: `${String(card.task_count)} ${card.task_count === 1 ? 'task' : 'tasks'}`,
        }
      : null,
  ].filter((c) => c !== null);
  return (
    <div
      className="relative -mx-3 -my-2.5 flex flex-col gap-2 px-3 py-2.5 text-base outline-offset-4 focus-visible:outline-2 focus-visible:outline-accent"
      id={id}
      role="group"
      aria-label={card.company_name}
      // Roving tab stop of the keyboard map: the card group is its focus target.
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={onActivate ? (active ? 0 : -1) : undefined}
      data-deal-key={card.deal}
      data-active={active}
      onFocus={onActivate}
    >
      <div className="flex items-center gap-2 text-fg">
        <button
          type="button"
          tabIndex={-1}
          className="min-w-0 truncate text-left font-semibold outline-offset-2 cursor-default after:absolute after:inset-0 focus-visible:outline-2 focus-visible:outline-accent"
          onClick={() => onOpen?.(card)}
        >
          {card.company_name}
        </button>
        <span className="flex-1" />
        {(isCustomer || days !== null) && (
          <span className="inline-flex items-center gap-1.5">
            {isCustomer && (
              <span className={cn(PROP, 'bg-accent-soft text-accent-ink inset-ring-0')}>
                {card.customer_badge ?? 'Customer'}
              </span>
            )}
            {days !== null && (
              <span
                className={PROP}
                title={`In this stage for ${String(days)} ${days === 1 ? 'day' : 'days'}`}
              >
                {days}d
              </span>
            )}
          </span>
        )}
        <Owner ownerId={card.owner_id} />
      </div>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-fg-3">
        {card.revenue ? (
          <span>{revenueMeta(card.revenue)}</span>
        ) : (
          <ValueText card={card} {...(unit ? { unit } : {})} {...(currency ? { currency } : {})} />
        )}
        {card.use_cases.length > 0 && <span>{card.use_cases.join(', ')}</span>}
      </div>
      {card.signal ? <SignalLine signal={card.signal} /> : null}
      {lost ? (
        <div className="text-xs text-fg-3">{card.lost_reason?.trim() || 'Not recorded'}</div>
      ) : (
        (next || counts.length > 0) && (
          <div className="flex flex-wrap items-center gap-2 text-xs text-fg-3">
            {next && <span className={cn(next.late && 'text-bad-ink')}>{next.text}</span>}
            {next && card.next_action?.suggested && <Pill>suggested</Pill>}
            {counts.length > 0 && (
              <span className="ml-auto inline-flex items-center gap-1.75 text-fg-3">
                {counts.map((c) => (
                  <span
                    key={c.label}
                    role="img"
                    aria-label={c.label}
                    className="inline-flex items-center gap-0.75"
                  >
                    <Icon icon={c.icon} size={12} />
                    {c.n}
                  </span>
                ))}
              </span>
            )}
          </div>
        )
      )}
    </div>
  );
}
