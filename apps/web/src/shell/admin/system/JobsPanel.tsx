import { Button, Input, Textarea } from '@wrapt/ui';
import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { AuditActor, AuditSubject } from '../audit/AuditValues';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import {
  postSystem,
  systemPageQuery,
  systemQuery,
  type Job,
  type Queue,
  type Workflow,
} from './api';
import {
  ActionFeedback,
  Choice,
  Confirmation,
  date,
  DataRow,
  Facts,
  Field,
  metadataNote,
  Panel,
  Status,
  SystemDrawer,
  Table,
  TechnicalId,
  useSystemAction,
  type SystemSearch,
} from './shared';

const retryStates = ['retryable', 'discarded', 'cancelled'];
const jobStates = ['available', 'running', 'retryable', 'completed', 'cancelled', 'discarded'];
function QueueRow({ queue }: { queue: Queue }) {
  const { api } = useShellServices();
  const client = useQueryClient();
  const action = useSystemAction(queue.paused ? 'Queue resumed' : 'Queue paused');
  return (
    <tr>
      <td className="font-mono text-sm">{queue.name}</td>
      <td>{queue.max_concurrency}</td>
      <td>{queue.available}</td>
      <td>{queue.running}</td>
      <td>{queue.retryable}</td>
      <td className="text-sm whitespace-nowrap">{date(queue.oldest_available_at)}</td>
      <td>
        <Status value={queue.paused ? 'paused' : 'active'} />
      </td>
      <td>
        <Button
          size="sm"
          disabled={action.disabled}
          onClick={() => {
            action.perform(
              (key) =>
                postSystem(
                  api,
                  queue.paused
                    ? '/api/v1/admin/queues/{name}:resume'
                    : '/api/v1/admin/queues/{name}:pause',
                  { name: queue.name },
                  key,
                ),
              (updated) => {
                client.setQueryData(
                  systemQuery(api, '/api/v1/admin/queues').queryKey,
                  (old: { items: Queue[] } | undefined) =>
                    old
                      ? {
                          items: old.items.map((row) =>
                            row.name === updated.name ? updated : row,
                          ),
                        }
                      : old,
                );
              },
            );
          }}
        >
          {queue.paused ? 'Resume' : 'Pause'}
        </Button>
        <ActionFeedback action={action} verb="update the queue" />
      </td>
    </tr>
  );
}

function JobRows({ jobs, open }: { jobs: Job[]; open: (id: string) => void }) {
  return (
    <Table label="Jobs" columns={['Kind', 'State', 'Queue', 'Attempts', 'Scheduled', 'Finished']}>
      {jobs.map((job) => (
        <DataRow
          key={job.id}
          onOpen={() => {
            open(job.id);
          }}
        >
          <td>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                open(job.id);
              }}
            >
              {job.kind}
            </Button>
          </td>
          <td>
            <Status value={job.state} />
          </td>
          <td>{job.queue}</td>
          <td>
            {job.attempt} / {job.max_attempts}
          </td>
          <td className="text-sm whitespace-nowrap">{date(job.scheduled_at)}</td>
          <td className="text-sm whitespace-nowrap">{date(job.finished_at, '—')}</td>
        </DataRow>
      ))}
    </Table>
  );
}

function OperationActor({ actor }: { actor: Job['actor'] }) {
  return <AuditActor entry={{ actor, actor_user_id: actor.user_id, agent_ref: actor.agent_ref }} />;
}
function JobMetadata({ job }: { job: Job }) {
  return (
    <>
      <Facts
        items={[
          ['Job', <TechnicalId value={job.id} label="job id" />],
          ['State', <Status value={job.state} />],
          ['Queue', job.queue],
          ['Priority', job.priority],
          ['Attempts', `${String(job.attempt)} / ${String(job.max_attempts)}`],
          ['Created', date(job.created_at)],
          ['Scheduled', date(job.scheduled_at)],
          ...(job.attempted_at === null
            ? []
            : [['Attempted', date(job.attempted_at)] satisfies [string, string]]),
          ['Finished', date(job.finished_at, '—')],
          ['Actor', <OperationActor actor={job.actor} />],
          ['Correlation', <TechnicalId value={job.correlation_id} label="correlation id" />],
          ['Ordering key', job.ordering_key ?? '—'],
          [
            'Progress',
            job.progress_pct === null ? (
              '—'
            ) : (
              <div className="flex items-center gap-2">
                <meter
                  min={0}
                  max={100}
                  value={job.progress_pct}
                  aria-label="Job progress"
                  className="h-1.5 w-28 accent-primary"
                />
                {job.progress_pct}%
              </div>
            ),
          ],
        ]}
      />
      <section aria-label="Argument names" className="flex flex-col gap-2">
        <h3 className="text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
          Argument names
        </h3>
        {job.args_keys.length ? (
          <ul className="flex flex-wrap gap-2">
            {job.args_keys.map((key) => (
              <li key={key} className="rounded-sm bg-sunken px-2 py-1 font-mono text-sm">
                {key}
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-sm text-fg-2">No arguments</p>
        )}
      </section>
      <section aria-label="Attempts" className="flex flex-col gap-2">
        <h3 className="text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">Attempts</h3>
        <Table label="Job attempts" columns={['Attempt', 'Time', 'Code']}>
          {job.errors.map((error, i) => (
            <tr key={i}>
              <td>{error.attempt}</td>
              <td>{date(error.at)}</td>
              <td className="font-mono text-sm">{error.code ?? '—'}</td>
            </tr>
          ))}
        </Table>
      </section>
      <p className="text-sm text-fg-2">{metadataNote}</p>
    </>
  );
}
function JobDrawer({ id, onClose }: { id: string; onClose: () => void }) {
  const { api } = useShellServices();
  const query = useQuery(systemQuery(api, '/api/v1/admin/jobs/{id}', { id }));
  const client = useQueryClient();
  const action = useSystemAction('Job updated');
  const [cancel, setCancel] = useState(false);
  const update = (job: Job) => {
    client.setQueryData(systemQuery(api, '/api/v1/admin/jobs/{id}', { id }).queryKey, job);
    setCancel(false);
  };
  return (
    <SystemDrawer title={query.data?.kind ?? 'Job'} onClose={onClose}>
      {query.isPending ? (
        <LoadingState label="Loading job" />
      ) : query.isError ? (
        <ErrorState
          title="Couldn't load job"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : (
        <>
          <JobMetadata job={query.data} />
          {!cancel && <ActionFeedback action={action} verb="update the job" />}
          <div className="flex gap-2">
            {retryStates.includes(query.data.state) && (
              <Button
                disabled={action.disabled}
                onClick={() => {
                  action.perform(
                    (key) => postSystem(api, '/api/v1/admin/jobs/{id}:retry', { id }, key),
                    update,
                  );
                }}
              >
                Retry job
              </Button>
            )}
            {!['completed', 'cancelled', 'discarded'].includes(query.data.state) && (
              <Button
                disabled={action.disabled}
                onClick={() => {
                  action.reset();
                  setCancel(true);
                }}
              >
                Cancel job
              </Button>
            )}
          </div>
          {cancel && (
            <Confirmation
              title="Cancel job?"
              description={`Cancel this ${query.data.kind} job. A running handler will be asked to stop.`}
              label="Cancel job"
              action={action}
              onClose={() => {
                setCancel(false);
              }}
              onConfirm={() => {
                action.perform(
                  (key) => postSystem(api, '/api/v1/admin/jobs/{id}:cancel', { id }, key),
                  update,
                );
              }}
            />
          )}
        </>
      )}
    </SystemDrawer>
  );
}

function WorkflowMetadata({ detail, onJob }: { detail: Workflow; onJob: (id: string) => void }) {
  const run = detail.run;
  return (
    <>
      <Facts
        items={[
          ['Workflow', <TechnicalId value={run.id} label="workflow id" />],
          ['State', <Status value={run.state} />],
          ['Subject', <AuditSubject value={run.subject_ref} />],
          ['Current step', run.current_step ?? '—'],
          ['Started', date(run.started_at)],
          ['Updated', date(run.updated_at)],
          ['Finished', date(run.finished_at)],
          ['Actor', <OperationActor actor={run.actor} />],
          ['Correlation', <TechnicalId value={run.correlation_id} label="correlation id" />],
        ]}
      />
      <Panel title="Steps">
        <Table label="Workflow steps" columns={['Name', 'State', 'Attempt', 'Started', 'Finished']}>
          {detail.steps.map((step, i) => (
            <tr key={i}>
              <td>{step.name}</td>
              <td>
                <Status value={step.state} />
              </td>
              <td>{step.attempt}</td>
              <td>{date(step.started_at)}</td>
              <td>{date(step.finished_at)}</td>
            </tr>
          ))}
        </Table>
        {!detail.steps.length && <p className="p-3 text-sm text-fg-2">No completed steps</p>}
      </Panel>
      <Panel title="Signals">
        <Table label="Workflow signals" columns={['Name', 'Received']}>
          {detail.signals.map((signal, i) => (
            <tr key={i}>
              <td>{signal.name}</td>
              <td>{date(signal.received_at)}</td>
            </tr>
          ))}
        </Table>
        {!detail.signals.length && <p className="p-3 text-sm text-fg-2">No signals received</p>}
      </Panel>
      <Panel title="Jobs">
        <JobRows jobs={detail.jobs} open={onJob} />
      </Panel>
      <p className="text-sm text-fg-2">
        Arguments, messages, step outputs and signal payloads are not shown here; they can hold
        restricted content.
      </p>
    </>
  );
}
function WorkflowDrawer({
  id,
  onClose,
  onJob,
}: {
  id: string;
  onClose: () => void;
  onJob: (id: string) => void;
}) {
  const { api } = useShellServices();
  const client = useQueryClient();
  const query = useQuery(systemQuery(api, '/api/v1/admin/workflows/{id}', { id }));
  const action = useSystemAction('Workflow cancelled');
  const [cancel, setCancel] = useState(false),
    [reason, setReason] = useState('');
  return (
    <SystemDrawer title={query.data?.run.kind ?? 'Workflow'} onClose={onClose}>
      {query.isPending ? (
        <LoadingState label="Loading workflow" />
      ) : query.isError ? (
        <ErrorState
          title="Couldn't load workflow"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : (
        <>
          <WorkflowMetadata detail={query.data} onJob={onJob} />
          {!['completed', 'cancelled', 'failed'].includes(query.data.run.state) && (
            <Button
              disabled={action.disabled}
              onClick={() => {
                action.reset();
                setCancel(true);
              }}
            >
              Cancel workflow
            </Button>
          )}
          {cancel && (
            <Confirmation
              title="Cancel workflow?"
              description={`Cancel this ${query.data.run.kind} workflow and its pending jobs.`}
              label="Cancel workflow"
              action={action}
              disabled={!reason.trim()}
              onClose={() => {
                setCancel(false);
              }}
              onConfirm={() => {
                action.perform(
                  (key) =>
                    postSystem(api, '/api/v1/admin/workflows/{id}:cancel', { id }, key, {
                      reason: reason.trim(),
                    }),
                  (updated) => {
                    client.setQueryData(
                      systemQuery(api, '/api/v1/admin/workflows/{id}', { id }).queryKey,
                      updated,
                    );
                    setCancel(false);
                  },
                );
              }}
            >
              <Field label="Reason">
                {(inputId) => (
                  <Textarea
                    id={inputId}
                    value={reason}
                    maxLength={2000}
                    onChange={(e) => {
                      setReason(e.target.value);
                    }}
                  />
                )}
              </Field>
            </Confirmation>
          )}
        </>
      )}
    </SystemDrawer>
  );
}

export function JobsPanel({ search, onChange }: SystemSearch) {
  const { api } = useShellServices();
  const queues = useQuery(systemQuery(api, '/api/v1/admin/queues'));
  const jobs = useInfiniteQuery(
    systemPageQuery(api, '/api/v1/admin/jobs', {
      queue: search.job_queue,
      state: search.job_state,
      kind: search.job_kind,
    }),
  );
  const workflows = useQuery(systemQuery(api, '/api/v1/admin/workflows'));
  const openJob = (id: string) => {
    onChange({ job: id, workflow: undefined });
  };
  const rows = jobs.data?.pages.flatMap((page) => page.items) ?? [];
  return (
    <div className="flex flex-col gap-5">
      {queues.isPending ? (
        <LoadingState label="Loading queues" />
      ) : queues.isError ? (
        <ErrorState
          title="Couldn't load queues"
          onRetry={() => {
            void queues.refetch();
          }}
        />
      ) : (
        <Panel title="Queues">
          <Table
            label="Queues"
            columns={[
              'Queue',
              'Limit',
              'Available',
              'Running',
              'Retryable',
              'Oldest waiting',
              'State',
              'Actions',
            ]}
          >
            {queues.data.items.map((queue) => (
              <QueueRow key={queue.name} queue={queue} />
            ))}
          </Table>
          {!queues.data.items.length && <EmptyState title="No queues" />}
        </Panel>
      )}
      <Panel
        title="Jobs"
        tools={
          <div className="flex flex-wrap gap-2">
            <Choice
              label="Job queue"
              value={search.job_queue ?? ''}
              items={[
                { value: '', label: 'All queues' },
                ...(queues.data?.items.map(({ name }) => ({ value: name, label: name })) ?? []),
              ]}
              onChange={(value) => {
                onChange({ job_queue: value || undefined });
              }}
            />
            <Choice
              label="Job state"
              value={search.job_state ?? ''}
              items={[
                { value: '', label: 'All states' },
                ...jobStates.map((value) => ({
                  value,
                  label: value.charAt(0).toUpperCase() + value.slice(1),
                })),
              ]}
              onChange={(value) => {
                onChange({ job_state: value || undefined });
              }}
            />
            <Input
              aria-label="Job kind"
              placeholder="Filter kind…"
              value={search.job_kind ?? ''}
              onChange={(e) => {
                onChange({ job_kind: e.target.value || undefined });
              }}
              className="w-44"
            />
          </div>
        }
      >
        {jobs.isPending ? (
          <LoadingState label="Loading jobs" />
        ) : jobs.isError ? (
          <ErrorState
            title="Couldn't load jobs"
            onRetry={() => {
              void jobs.refetch();
            }}
          />
        ) : (
          <>
            <JobRows jobs={rows} open={openJob} />
            {!rows.length && <EmptyState title="No jobs match these filters" />}
            {jobs.hasNextPage && (
              <div className="p-3">
                <Button
                  disabled={jobs.isFetchingNextPage}
                  onClick={() => {
                    void jobs.fetchNextPage();
                  }}
                >
                  Load more jobs
                </Button>
              </div>
            )}
          </>
        )}
      </Panel>
      {workflows.isPending ? (
        <LoadingState label="Loading workflows" />
      ) : workflows.isError ? (
        <ErrorState
          title="Couldn't load workflows"
          onRetry={() => {
            void workflows.refetch();
          }}
        />
      ) : (
        <Panel title="Workflows">
          <Table label="Workflows" columns={['Kind', 'State', 'Subject', 'Started', 'Updated']}>
            {workflows.data.items.map((run) => (
              <DataRow
                key={run.id}
                onOpen={() => {
                  onChange({ workflow: run.id, job: undefined });
                }}
              >
                <td>
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => {
                      onChange({ workflow: run.id, job: undefined });
                    }}
                  >
                    {run.kind}
                  </Button>
                </td>
                <td>
                  <Status value={run.state} />
                </td>
                <td>
                  <AuditSubject value={run.subject_ref} />
                </td>
                <td className="text-sm whitespace-nowrap">{date(run.started_at)}</td>
                <td className="text-sm whitespace-nowrap">{date(run.updated_at)}</td>
              </DataRow>
            ))}
          </Table>
          {!workflows.data.items.length && <EmptyState title="No workflows" />}
        </Panel>
      )}
      {search.job ? (
        <JobDrawer
          key={search.job}
          id={search.job}
          onClose={() => {
            onChange({ job: undefined });
          }}
        />
      ) : (
        search.workflow && (
          <WorkflowDrawer
            key={search.workflow}
            id={search.workflow}
            onClose={() => {
              onChange({ workflow: undefined });
            }}
            onJob={openJob}
          />
        )
      )}
    </div>
  );
}
