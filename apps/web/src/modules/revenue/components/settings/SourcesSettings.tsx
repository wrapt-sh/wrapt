import { Button } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState, type SyntheticEvent } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { sourceCommand, sourcesQuery, type SourceCommand } from '../../api';
import { dayEnd, dayStart, relativeTime } from '../../format';
import type { RevenueSourceSummary as Source } from '../../types';
import { Panel, Table, TD, TH } from '../Panel';
import { Faint, LoadError, Loading } from '../parts';
import { describeError, InlineError, isForbidden, reasonOf, Result, Text } from './kit';

const LABEL: Record<SourceCommand, string> = {
  pause: 'Pause',
  resume: 'Resume',
  pull: 'Pull now',
  backfill: 'Backfill',
  replay: 'Replay',
};

const STATUS: Record<Source['status'], string> = {
  active: 'Active',
  paused: 'Paused',
  invalid_credentials: 'Credentials need attention',
};

interface Run {
  command: SourceCommand;
  source: Source;
  window?: { from: string; to: string };
}

/** What a command did, in a sentence. */
function done({ command, source, window }: Run): string {
  switch (command) {
    case 'pause':
      return `Paused ${source.label}.`;
    case 'resume':
      return `Resumed ${source.label}.`;
    case 'pull':
      return `Pulled ${source.label}.`;
    case 'backfill':
      return `Backfill of ${source.label} started.`;
    case 'replay':
      return `Replayed ${window?.from ?? ''} to ${window?.to ?? ''} of ${source.label}.`;
  }
}

function ReplayForm({
  source,
  busy,
  onRun,
  onCancel,
}: {
  source: Source;
  busy: boolean;
  onRun: (window: { from: string; to: string }) => void;
  onCancel: () => void;
}) {
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (from && to) onRun({ from, to });
  };
  return (
    <Panel
      title={`Replay ${source.label}`}
      note="Rebuilds the raw tables of a window from the archive"
    >
      <form onSubmit={submit} className="flex flex-wrap items-end gap-3">
        <Text label="From" type="date" value={from} onChange={setFrom} disabled={false} />
        <Text label="To" type="date" value={to} onChange={setTo} disabled={false} />
        <Button type="submit" size="sm" disabled={!from || !to || from > to || busy}>
          Replay window
        </Button>
        <Button type="button" variant="ghost" size="sm" onClick={onCancel}>
          Cancel
        </Button>
      </form>
    </Panel>
  );
}

function SourceRow({
  source,
  busy,
  onRun,
  onReplay,
}: {
  source: Source;
  busy: boolean;
  onRun: (command: SourceCommand) => void;
  onReplay: () => void;
}) {
  return (
    <tr className="group/row">
      <td className={TD}>
        <div>{source.label}</div>
        <Faint>{source.stripe_account_id}</Faint>
      </td>
      <td className={TD}>
        <div>{STATUS[source.status]}</div>
        {source.pause_reason ? <Faint>{source.pause_reason}</Faint> : null}
        {source.consecutive_failures > 0 ? (
          <Faint>{`${String(source.consecutive_failures)} failures in a row`}</Faint>
        ) : null}
      </td>
      <td className={TD}>{relativeTime(source.last_event_at)}</td>
      <td className={TD}>{relativeTime(source.last_pull_at)}</td>
      <td className={TD}>{relativeTime(source.last_backfill_at)}</td>
      <td className={TD}>
        <div className="flex flex-wrap items-center justify-end gap-1">
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => {
              onRun(source.status === 'paused' ? 'resume' : 'pause');
            }}
          >
            {source.status === 'paused' ? 'Resume' : 'Pause'}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => {
              onRun('pull');
            }}
          >
            Pull now
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => {
              onRun('backfill');
            }}
          >
            Backfill
          </Button>
          <Button variant="ghost" size="sm" disabled={busy} onClick={onReplay}>
            Replay…
          </Button>
        </div>
      </td>
    </tr>
  );
}

/**
 * Settings: Sources (DT7c-b S4, D21). Status, last sync and the commands of every connected
 * Stripe source; connecting one is the integrations screen's job (a link, not a second form).
 * Revenue admins only: the server refuses everybody else and the page says so.
 */
export function SourcesSettings() {
  const sources = useQuery(sourcesQuery());
  const [notice, setNotice] = useState<string | null>(null);
  const user = useCurrentUser();
  const [failure, setFailure] = useState<string | null>(null);
  const [replaying, setReplaying] = useState<string | null>(null);
  const run = useMutation({
    mutationFn: ({ command, source, window }: Run) =>
      sourceCommand(
        command,
        source.key,
        command === 'replay' && window
          ? { from: dayStart(window.from), to: dayEnd(window.to) }
          : undefined,
      ),
    onMutate: () => {
      setNotice(null);
      setFailure(null);
    },
    onSuccess: (_, variables) => {
      setNotice(done(variables));
      if (variables.command === 'replay') setReplaying(null);
    },
    onError: (error, { command, source }) => {
      setFailure(
        `${LABEL[command]} failed for ${source.label}. ${describeError(
          error,
          'The server could not do that.',
          (e) => (reasonOf(e) === 'source_paused' ? 'The source is paused.' : undefined),
        )}`,
      );
    },
  });
  const items = sources.data?.items;
  const replayed = items?.find((s) => s.key === replaying);
  return (
    <div className="grid gap-4" data-revenue-settings="sources">
      <Panel
        title="Sources"
        note="Stripe accounts Revenue reads"
        actions={
          <span className="flex items-center gap-3">
            <Link
              to="/admin/$section"
              params={{ section: 'integrations' }}
              className="text-accent-ink hover:underline"
            >
              Connect Stripe
            </Link>
            {user.role === 'admin' ? (
              <Button
                size="sm"
                nativeButton={false}
                render={<Link to="/revenue" search={{ setup: 1 }} />}
              >
                Set up again
              </Button>
            ) : null}
          </span>
        }
      >
        {notice ? <Result>{notice}</Result> : null}
        {failure ? <InlineError className="mb-3">{failure}</InlineError> : null}
        {!items ? (
          sources.isError ? (
            isForbidden(sources.error) ? (
              <InlineError>The sources are visible to revenue admins.</InlineError>
            ) : (
              <LoadError what="The sources" />
            )
          ) : (
            <Loading />
          )
        ) : items.length === 0 ? (
          <p className="text-fg-3">No Stripe account is connected yet.</p>
        ) : (
          <Table>
            <thead>
              <tr>
                <th className={TH}>Source</th>
                <th className={TH}>Status</th>
                <th className={TH}>Last event</th>
                <th className={TH}>Last pull</th>
                <th className={TH}>Last backfill</th>
                <th className={TH}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((source) => (
                <SourceRow
                  key={source.key}
                  source={source}
                  busy={run.isPending}
                  onRun={(command) => {
                    run.mutate({ command, source });
                  }}
                  onReplay={() => {
                    setReplaying(source.key);
                  }}
                />
              ))}
            </tbody>
          </Table>
        )}
      </Panel>
      {replayed ? (
        <ReplayForm
          source={replayed}
          busy={run.isPending}
          onRun={(window) => {
            run.mutate({ command: 'replay', source: replayed, window });
          }}
          onCancel={() => {
            setReplaying(null);
          }}
        />
      ) : null}
    </div>
  );
}
