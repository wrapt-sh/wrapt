import {
  Button,
  Drawer,
  DrawerBody,
  DrawerContent,
  DrawerHeader,
  DrawerTitle,
  Icon,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Copy } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { auditDetailQuery, type AuditDetail, type EventSummary } from './api';
import { actorFields, AuditActor, AuditSubject, categoryLabels, Outcome } from './AuditValues';
import { auditDateTime } from './search';

function TechnicalId({ value, label }: { value: string | null; label: string }) {
  const [copied, setCopied] = useState(false);
  const [failed, setFailed] = useState(false);
  return value ? (
    <span className="inline-flex items-center gap-1">
      <span className="font-mono text-sm" title={value}>
        {value.slice(0, 8)}…{value.slice(-4)}
      </span>
      <Button
        size="icon-sm"
        variant="ghost"
        aria-label={`Copy ${label}`}
        onClick={() => {
          void navigator.clipboard.writeText(value).then(
            () => {
              setCopied(true);
            },
            () => {
              setFailed(true);
            },
          );
        }}
      >
        <Icon icon={Copy} size={12} />
      </Button>
      {copied && (
        <span role="status" className="text-sm text-fg-2">
          Copied
        </span>
      )}
      {failed && (
        <span role="status" className="text-sm text-fg-2">
          Could not copy
        </span>
      )}
    </span>
  ) : (
    <span className="text-fg-3">—</span>
  );
}
function DetailSection({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <h3 className="text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">{title}</h3>
      {children}
    </section>
  );
}
function JsonBlock({ value }: { value: unknown }) {
  return (
    <pre className="m-0 max-w-full overflow-x-auto rounded-md border border-line bg-bg px-3 py-2.5 font-mono text-sm leading-relaxed whitespace-pre-wrap break-words">
      {JSON.stringify(value, null, 2)}
    </pre>
  );
}

function ChainEvent({
  event,
  zone,
  onOpen,
}: {
  event: EventSummary;
  zone: string;
  onOpen: (id: string) => void;
}) {
  const actor = actorFields(event.actor);
  return (
    <li className="flex flex-wrap items-center gap-2 rounded-md border border-line px-2.5 py-2 text-md">
      {event.audit_entry_id ? (
        <Button
          size="sm"
          variant="ghost"
          onClick={() => {
            if (event.audit_entry_id) onOpen(event.audit_entry_id);
          }}
        >
          {event.type}
        </Button>
      ) : (
        <span>{event.type}</span>
      )}
      <AuditSubject value={event.subject_ref} />
      <AuditActor
        entry={{
          actor: event.actor,
          actor_user_id: typeof actor['user_id'] === 'string' ? actor['user_id'] : null,
          agent_ref: null,
        }}
      />
      <time className="text-sm text-fg-2" dateTime={event.occurred_at}>
        {auditDateTime(event.occurred_at, zone)}
      </time>
    </li>
  );
}

function DetailBody({
  detail,
  zone,
  onOpen,
}: {
  detail: AuditDetail;
  zone: string;
  onOpen: (id: string) => void;
}) {
  const { entry, event } = detail;
  const facts: [string, ReactNode][] = [
    [
      'Time',
      <time dateTime={entry.occurred_at}>
        {auditDateTime(entry.occurred_at, zone)} ({zone})
      </time>,
    ],
    ['Category', categoryLabels[entry.category] ?? entry.category],
    ['Actor', <AuditActor entry={entry} />],
    ['Subject', <AuditSubject value={entry.subject_ref} />],
    ['Request', <TechnicalId value={entry.request_id} label="request id" />],
    ['Correlation', <TechnicalId value={entry.correlation_id} label="correlation id" />],
    ['Event', <TechnicalId value={entry.event_id} label="event id" />],
    ...(entry.ip ? [['IP address', entry.ip] as [string, ReactNode]] : []),
    ...(entry.user_agent ? [['User agent', entry.user_agent] as [string, ReactNode]] : []),
  ];
  return (
    <>
      <dl className="grid grid-cols-[130px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 text-md">
        {facts.map(([label, value]) => (
          <div key={label} className="contents">
            <dt className="text-fg-3">{label}</dt>
            <dd className="min-w-0 break-words">{value}</dd>
          </div>
        ))}
      </dl>
      <DetailSection title="Details">
        <JsonBlock value={entry.details} />
      </DetailSection>
      <DetailSection title="Event payload">
        {detail.event_state === 'none' ? (
          <p className="text-md text-fg-2">This entry has no event.</p>
        ) : detail.event_state === 'expired' ? (
          <p className="text-md text-fg-2">This event has expired from the event store.</p>
        ) : event?.payload_hidden ? (
          <p className="text-md text-fg-2">
            Event payload is hidden. You do not have access to this content.
          </p>
        ) : (
          <>
            <JsonBlock value={event?.payload ?? null} />
            {event?.facets != null && (
              <DetailSection title="Facets">
                <JsonBlock value={event.facets} />
              </DetailSection>
            )}
          </>
        )}
      </DetailSection>
      <DetailSection title="Causation chain">
        <ol className="flex flex-col gap-2">
          {detail.causes.map((cause) => (
            <ChainEvent key={cause.id} event={cause} zone={zone} onOpen={onOpen} />
          ))}
          <li
            aria-current="true"
            className="rounded-md border border-line-2 bg-sunken px-2.5 py-2 text-md"
          >
            <span className="mr-2 text-xs text-fg-2">This event</span>
            {entry.action}
          </li>
          {detail.effects.map((effect) => (
            <ChainEvent key={effect.id} event={effect} zone={zone} onOpen={onOpen} />
          ))}
        </ol>
        {!detail.causes.length && !detail.effects.length && (
          <p className="text-sm text-fg-2">No linked events.</p>
        )}
      </DetailSection>
      <DetailSection title="Same request">
        {detail.related.length ? (
          <ul className="flex flex-col gap-2">
            {detail.related.map((related) => (
              <li
                key={related.id}
                className="flex flex-wrap items-center gap-2 rounded-md border border-line px-2.5 py-2 text-md"
              >
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    onOpen(related.id);
                  }}
                >
                  {related.action}
                </Button>
                <Outcome value={related.outcome} />
                <AuditActor entry={related} />
                <AuditSubject value={related.subject_ref} />
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-md text-fg-2">No other entries in this request.</p>
        )}
      </DetailSection>
    </>
  );
}

export function AuditDrawer({
  id,
  zone,
  onOpen,
  onClose,
  invoker,
}: {
  id: string;
  zone: string;
  onOpen: (id: string) => void;
  onClose: () => void;
  invoker: HTMLElement | null;
}) {
  const { api } = useShellServices();
  const query = useQuery(auditDetailQuery(api, id));
  useShortcutScope('overlay:admin-audit', true);
  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DrawerContent finalFocus={() => invoker}>
        <DrawerHeader>
          <div className="flex flex-wrap items-center gap-2">
            <DrawerTitle className="min-w-0 break-words">
              {query.data?.entry.action ?? 'Audit entry'}
            </DrawerTitle>
            {query.data && <Outcome value={query.data.entry.outcome} />}
          </div>
        </DrawerHeader>
        <DrawerBody>
          {query.isPending && <LoadingState label="Loading audit entry" />}
          {query.isError && (
            <ErrorState
              title="Couldn't load this audit entry"
              onRetry={() => {
                void query.refetch();
              }}
            />
          )}
          {query.data && <DetailBody detail={query.data} zone={zone} onOpen={onOpen} />}
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}
