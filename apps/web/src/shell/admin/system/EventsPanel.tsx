import { Button, Input } from '@wrapt/ui';
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { AuditSubject } from '../audit/AuditValues';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { postSystem, systemPageQuery, systemQuery, type Consumer, type DeadLetter } from './api';
import {
  ActionFeedback,
  Choice,
  Confirmation,
  date,
  Field,
  hiddenError,
  Panel,
  Status,
  Table,
  TechnicalId,
  useSystemAction,
  type SystemSearch,
} from './shared';

function ConsumerRow({ consumer }: { consumer: Consumer }) {
  const { api } = useShellServices();
  const action = useSystemAction('Consumer updated');
  const [reset, setReset] = useState(false);
  const [target, setTarget] = useState('head');
  const [position, setPosition] = useState('0');
  const to = target === 'head' ? consumer.head_feed_seq : Number(position);
  return (
    <tr>
      <td className="font-mono text-sm">
        {consumer.name}
        {!consumer.registered && <span className="block text-fg-2">Not registered</span>}
      </td>
      <td>
        <Status value={consumer.state} />
        {consumer.blocked_reason && (
          <span className="block text-sm text-fg-2">{consumer.blocked_reason}</span>
        )}
      </td>
      <td>{consumer.lag}</td>
      <td className="font-mono text-sm">{consumer.last_feed_seq ?? '—'}</td>
      <td className="font-mono text-sm">{consumer.head_feed_seq}</td>
      <td>{consumer.open_dead_letters}</td>
      <td className="max-w-64 text-sm text-fg-2">
        {consumer.error_hidden ? hiddenError : (consumer.last_error ?? '—')}
      </td>
      <td className="text-sm whitespace-nowrap">{date(consumer.updated_at)}</td>
      <td>
        <div className="flex flex-wrap gap-1">
          {consumer.state === 'blocked' && (
            <Button
              size="sm"
              disabled={action.disabled || !consumer.registered}
              onClick={() => {
                action.perform((key) =>
                  postSystem(
                    api,
                    '/api/v1/admin/events/consumers/{name}:unblock',
                    { name: consumer.name },
                    key,
                  ),
                );
              }}
            >
              Unblock
            </Button>
          )}
          {consumer.open_dead_letters > 0 && (
            <Button
              size="sm"
              disabled={action.disabled || !consumer.registered}
              onClick={() => {
                action.perform((key) =>
                  postSystem(
                    api,
                    '/api/v1/admin/events/consumers/{name}:replay',
                    { name: consumer.name },
                    key,
                  ),
                );
              }}
            >
              Replay parked
            </Button>
          )}
          <Button
            size="sm"
            disabled={action.disabled || !consumer.registered}
            onClick={() => {
              action.reset();
              setReset(true);
            }}
          >
            Reset cursor
          </Button>
        </div>
        {!reset && <ActionFeedback action={action} verb="update the consumer" />}
        {reset && (
          <Confirmation
            title="Reset consumer cursor?"
            description={`Reset ${consumer.name}. Moving the cursor can replay events or leave events unprocessed.`}
            label="Reset cursor"
            action={action}
            disabled={
              !Number.isSafeInteger(to) ||
              to < 0 ||
              to > consumer.head_feed_seq ||
              (target === 'position' && !position.trim())
            }
            onClose={() => {
              setReset(false);
            }}
            onConfirm={() => {
              action.perform(
                (key) =>
                  postSystem(
                    api,
                    '/api/v1/admin/events/consumers/{name}:reset',
                    { name: consumer.name },
                    key,
                    { to_feed_seq: to },
                  ),
                () => {
                  setReset(false);
                },
              );
            }}
          >
            <div className="flex flex-col gap-3">
              <Choice
                label="Reset target"
                value={target}
                onChange={setTarget}
                items={[
                  { value: 'head', label: 'To head' },
                  { value: 'position', label: 'To a position' },
                ]}
              />
              {target === 'position' && (
                <Field label="Feed position">
                  {(id) => (
                    <Input
                      id={id}
                      type="number"
                      min={0}
                      max={consumer.head_feed_seq}
                      step={1}
                      value={position}
                      onChange={(e) => {
                        setPosition(e.target.value);
                      }}
                    />
                  )}
                </Field>
              )}
            </div>
          </Confirmation>
        )}
      </td>
    </tr>
  );
}

function DeadLetterRow({ letter }: { letter: DeadLetter }) {
  const { api } = useShellServices();
  const action = useSystemAction('Dead letter updated');
  const [skip, setSkip] = useState(false);
  return (
    <tr>
      <td>
        {letter.event_type ?? 'Event expired'}
        <div className="text-fg-2">
          <TechnicalId value={letter.event_id} label="event id" />
        </div>
      </td>
      <td>
        <AuditSubject value={letter.subject_ref} />
      </td>
      <td className="font-mono text-sm">{letter.consumer}</td>
      <td>
        {letter.reason}
        <div>
          <Status value={letter.resolved_at ? 'resolved' : 'open'} />
        </div>
      </td>
      <td className="max-w-64 text-sm text-fg-2">
        {letter.error_hidden ? hiddenError : (letter.error ?? '—')}
      </td>
      <td>{letter.attempts}</td>
      <td className="text-sm whitespace-nowrap">{date(letter.parked_at)}</td>
      <td>
        <TechnicalId value={letter.id} label="dead-letter id" />
      </td>
      <td>
        <div className="flex gap-1">
          <Button
            size="sm"
            disabled={action.disabled || Boolean(letter.resolved_at)}
            onClick={() => {
              action.perform((key) =>
                postSystem(
                  api,
                  '/api/v1/admin/events/dead-letters/{id}:retry',
                  { id: letter.id },
                  key,
                ),
              );
            }}
          >
            Retry
          </Button>
          <Button
            size="sm"
            disabled={action.disabled || Boolean(letter.resolved_at)}
            onClick={() => {
              action.reset();
              setSkip(true);
            }}
          >
            Skip
          </Button>
        </div>
        {!skip && <ActionFeedback action={action} verb="update the dead letter" />}
        {skip && (
          <Confirmation
            title="Skip this event?"
            description={`Mark this parked event for ${letter.consumer} as resolved without running its handler.`}
            label="Skip event"
            action={action}
            onClose={() => {
              setSkip(false);
            }}
            onConfirm={() => {
              action.perform(
                (key) =>
                  postSystem(
                    api,
                    '/api/v1/admin/events/dead-letters/{id}:skip',
                    { id: letter.id },
                    key,
                  ),
                () => {
                  setSkip(false);
                },
              );
            }}
          />
        )}
      </td>
    </tr>
  );
}

export function EventsPanel({ search, onChange }: SystemSearch) {
  const { api } = useShellServices();
  const consumers = useQuery(systemQuery(api, '/api/v1/admin/events/consumers'));
  const letters = useInfiniteQuery(
    systemPageQuery(api, '/api/v1/admin/events/dead-letters', {
      consumer: search.dl_consumer,
      state: search.dl_state ?? 'open',
    }),
  );
  const rows = letters.data?.pages.flatMap((page) => page.items) ?? [];
  return (
    <div className="flex flex-col gap-5">
      {consumers.isPending ? (
        <LoadingState label="Loading consumers" />
      ) : consumers.isError ? (
        <ErrorState
          title="Couldn't load consumers"
          onRetry={() => {
            void consumers.refetch();
          }}
        />
      ) : (
        <Panel title="Event consumers">
          <Table
            label="Event consumers"
            columns={[
              'Consumer',
              'State',
              'Lag',
              'Cursor',
              'Head',
              'Open dead letters',
              'Last error',
              'Updated',
              'Actions',
            ]}
          >
            {consumers.data.items.map((consumer) => (
              <ConsumerRow key={consumer.name} consumer={consumer} />
            ))}
          </Table>
          {!consumers.data.items.length && <EmptyState title="No event consumers" />}
        </Panel>
      )}
      <Panel
        title="Dead letters"
        tools={
          <div className="flex flex-wrap gap-2">
            <Choice
              label="Dead-letter consumer"
              value={search.dl_consumer ?? ''}
              items={[
                { value: '', label: 'All consumers' },
                ...(consumers.data?.items.map(({ name }) => ({ value: name, label: name })) ?? []),
              ]}
              onChange={(value) => {
                onChange({ dl_consumer: value || undefined });
              }}
            />
            <Choice
              label="Dead-letter state"
              value={search.dl_state ?? 'open'}
              items={[
                { value: 'open', label: 'Open' },
                { value: 'resolved', label: 'Resolved' },
                { value: 'all', label: 'All' },
              ]}
              onChange={(value) => {
                onChange({ dl_state: value });
              }}
            />
          </div>
        }
      >
        {letters.isPending ? (
          <LoadingState label="Loading dead letters" />
        ) : letters.isError ? (
          <ErrorState
            title="Couldn't load dead letters"
            onRetry={() => {
              void letters.refetch();
            }}
          />
        ) : (
          <>
            <Table
              label="Dead letters"
              columns={[
                'Event',
                'Subject',
                'Consumer',
                'Reason',
                'Error',
                'Attempts',
                'Parked',
                'ID',
                'Actions',
              ]}
            >
              {rows.map((letter) => (
                <DeadLetterRow key={letter.id} letter={letter} />
              ))}
            </Table>
            {!rows.length && <EmptyState title="No dead letters match these filters" />}
            {letters.hasNextPage && (
              <div className="p-3">
                <Button
                  disabled={letters.isFetchingNextPage}
                  onClick={() => {
                    void letters.fetchNextPage();
                  }}
                >
                  Load more dead letters
                </Button>
              </div>
            )}
          </>
        )}
      </Panel>
    </div>
  );
}
