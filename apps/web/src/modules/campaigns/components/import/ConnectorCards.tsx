import { Button, cn, Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import type { ReactNode } from 'react';
import { Panel } from '@/shell/sdk';
import { CONNECT_TEXT, type ConnectorCard } from '../../import-model';
import { formatMoney } from '../../model';
import { dayText, monthName, plural, relativeDay } from './import-format';
import { AdminLink, StatusBadge } from './import-parts';

const DT = 'text-fg-3';

function LastImport({ at }: { at: string | null }) {
  if (at === null) return <span className="text-fg-3">Nothing imported yet</span>;
  return (
    <>
      {dayText(at)} <span className="text-fg-3">· {relativeDay(at)}</span>
    </>
  );
}

/** The state of the unattributed-spend read: "None" is only for a successful empty answer. */
export type UnattributedState = 'loading' | 'error' | 'ready';

function Unattributed({
  card,
  state,
  onRetry,
}: {
  card: ConnectorCard;
  state: UnattributedState;
  onRetry: () => void;
}) {
  if (state === 'loading') return <span className="text-fg-3">Loading…</span>;
  if (state === 'error') {
    return (
      <span className="inline-flex items-center gap-2">
        <span className="text-bad-ink">Could not load</span>
        <Button size="sm" onClick={onRetry}>
          Try again
        </Button>
      </span>
    );
  }
  const row = card.unattributed;
  if (row === null || row.objects === 0) return <span className="text-fg-3">None</span>;
  return (
    <>
      {formatMoney(row.amount)}{' '}
      <span className="text-fg-3">
        · {plural(row.objects, 'unmapped object', 'unmapped objects')}, {monthName(row.month)}
      </span>
    </>
  );
}

/** A warning line (the mockup's `.linkrow`): `bad` for an expired or nearly expired token. */
function Callout({ tone, children }: { tone: 'bad' | 'warn'; children: ReactNode }) {
  return (
    <div
      className={cn(
        'flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border px-2.5 py-1.75 text-[12.5px]',
        tone === 'bad' ? 'border-bad text-bad-ink' : 'border-warn text-warn-ink',
      )}
    >
      <Icon icon={Info} size={14} />
      {children}
    </div>
  );
}

function CardBody({
  card,
  admin,
  unattributed,
  onRetry,
}: {
  card: ConnectorCard;
  admin: boolean;
  unattributed: UnattributedState;
  onRetry: () => void;
}) {
  if (card.state === 'connect') {
    return (
      <p className="text-[12.5px] text-fg-2">
        The connector is installed but not connected.{' '}
        {admin ? (
          <AdminLink section="integrations">{CONNECT_TEXT}</AdminLink>
        ) : (
          'An admin connects it under Admin, Integrations.'
        )}
      </p>
    );
  }
  const { tokenExpiry: token } = card;
  return (
    <div className="flex flex-col gap-2">
      {card.total === 0 ? (
        <p className="text-[12.5px] text-fg-2">
          Connected. Its ad accounts appear here once they are discovered.
        </p>
      ) : (
        <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-[12.5px]">
          <dt className={DT}>Last import</dt>
          <dd>
            <LastImport at={card.lastImport} />
          </dd>
          <dt className={DT}>Unattributed</dt>
          <dd>
            <Unattributed card={card} state={unattributed} onRetry={onRetry} />
          </dd>
        </dl>
      )}
      {token === null ? null : (
        <Callout tone={token.tone}>
          <span className="min-w-0 flex-1">{token.text}</span>
        </Callout>
      )}
      {card.staleSince === null ? null : (
        <p className="text-[12.5px] text-warn-ink">Stale since {dayText(card.staleSince)}</p>
      )}
      {card.detail !== null && token === null ? (
        <p className="flex items-start gap-1.5 text-[12.5px] text-fg-3">
          <Icon icon={Info} size={14} className="mt-0.5 shrink-0" />
          <span>{card.detail}</span>
        </p>
      ) : null}
      {admin && (card.reconnect || token !== null) ? (
        <p className="text-[12.5px]">
          <AdminLink section="integrations">Open Admin, Integrations</AdminLink>
        </p>
      ) : null}
    </div>
  );
}

/**
 * One card per ad platform (mockup `cpAdCard`): the status pill of its worst account, accounts on
 * of total, the last import with a relative day, the latest month's unattributed spend, a token
 * warning, the stale day and the worst account's detail. Stale data says "stale since", never zero.
 */
export function ConnectorCards({
  cards,
  admin,
  unattributed,
  onRetry,
}: {
  cards: readonly ConnectorCard[];
  admin: boolean;
  unattributed: UnattributedState;
  onRetry: () => void;
}) {
  return (
    <div className="grid grid-cols-2 gap-3 max-[900px]:grid-cols-1">
      {cards.map((card) => (
        <Panel
          key={card.platform}
          title={card.title}
          actions={
            card.state === 'account' && card.total > 0 ? (
              <>
                {card.worst === null ? null : <StatusBadge status={card.worst} />}
                <span className="text-fg-3">
                  {card.on} of {plural(card.total, 'account', 'accounts')} on
                </span>
              </>
            ) : null
          }
        >
          <CardBody card={card} admin={admin} unattributed={unattributed} onRetry={onRetry} />
        </Panel>
      ))}
    </div>
  );
}
