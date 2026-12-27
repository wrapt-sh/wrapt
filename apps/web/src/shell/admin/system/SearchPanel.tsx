import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { postSystem, systemQuery, type ReindexBody } from './api';
import {
  ActionFeedback,
  Choice,
  date,
  Panel,
  Status,
  Table,
  TechnicalId,
  useSystemAction,
} from './shared';

export function SearchPanel() {
  const { api } = useShellServices();
  const query = useQuery(systemQuery(api, '/api/v1/admin/search/kinds'));
  const action = useSystemAction('Search reindex enqueued');
  const [mode, setMode] = useState<NonNullable<ReindexBody['mode']>>('full');
  const [job, setJob] = useState<string>();
  const reindex = (kind?: string) => {
    action.perform(
      (key) =>
        postSystem(api, '/api/v1/admin/search:reindex', {}, key, {
          mode,
          ...(kind ? { kinds: [kind] } : {}),
        }),
      (accepted) => {
        setJob(accepted.job_id);
      },
    );
  };
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <Choice
          label="Reindex mode"
          value={mode}
          items={[
            { value: 'full', label: 'Full' },
            { value: 'missing', label: 'Missing only' },
          ]}
          onChange={(next) => {
            setMode(next === 'missing' ? 'missing' : 'full');
          }}
        />
        <Button
          disabled={action.disabled || !query.data?.items.length}
          onClick={() => {
            reindex();
          }}
        >
          Reindex all
        </Button>
      </div>
      <ActionFeedback action={action} verb="reindex search" />
      {job && (
        <div role="status" className="flex items-center gap-2 text-md">
          Enqueued <TechnicalId value={job} label="enqueued job id" />
          <Link
            to="/admin/$section"
            params={{ section: 'system' }}
            search={{ tab: 'jobs', job }}
            className="text-accent hover:underline"
          >
            View job
          </Link>
        </div>
      )}
      {query.isPending ? (
        <LoadingState label="Loading search kinds" />
      ) : query.isError ? (
        <ErrorState
          title="Couldn't load search kinds"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : (
        <Panel title="Search kinds">
          <Table
            label="Search kinds"
            columns={['Kind', 'Last full run', 'Started', 'State', 'Cleanup', 'Actions']}
          >
            {query.data.items.map((kind) => (
              <tr key={kind.kind}>
                <td className="font-mono text-sm">{kind.kind}</td>
                <td className="text-sm whitespace-nowrap">{date(kind.completed_at)}</td>
                <td className="text-sm whitespace-nowrap">{date(kind.run_started_at)}</td>
                <td>
                  <Status value={kind.running ? 'running' : 'idle'} />
                </td>
                <td>{kind.cleanup_blocked ? <Status value="blocked" /> : 'Clear'}</td>
                <td>
                  <Button
                    size="sm"
                    disabled={action.disabled}
                    onClick={() => {
                      reindex(kind.kind);
                    }}
                  >
                    Reindex
                  </Button>
                </td>
              </tr>
            ))}
          </Table>
          {!query.data.items.length && <EmptyState title="No search kinds" />}
        </Panel>
      )}
    </div>
  );
}
