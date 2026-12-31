import { Button, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { isStepUpRequired, StepUpPrompt } from '@/shell/auth/StepUp';
import { AuthError, AuthNote } from '@/shell/onboarding/public/AuthCard';
import { useShellServices } from '@/shell/services';
import type { DemoReport } from '@/shell/setup/panel-api';
import { setupDemoQuery, useChangeDemo } from '@/shell/setup/panel-queries';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Panel, Table } from '../system/shared';

type Action = 'apply' | 'remove';

const label = (module: string): string => `${module.charAt(0).toUpperCase()}${module.slice(1)}`;

/** `2 tasks`, `1 task`: the module id is plural already. */
const counted = (n: number, module: string): string =>
  `${String(n)} ${n === 1 ? module.replace(/s$/, '') : module}`;

/** `Tasks 12, Notes 5` for the modules that did something; null when none did. */
function summary(modules: readonly { module: string; count: number }[]): string | null {
  const parts = modules
    .filter((m) => m.count > 0)
    .map((m) => `${label(m.module)} ${String(m.count)}`);
  return parts.length === 0 ? null : parts.join(', ');
}

/** What the last run did (mockup `demoCard`): added, or removed with the items that were kept. */
function Report({ report, action }: { report: DemoReport; action: Action }) {
  const kept = report.modules.filter((m) => m.kept > 0);
  const problems = report.modules.filter((m) => m.error !== null || m.skipped !== null);
  return (
    <AuthNote role="status">
      <span className="flex flex-col gap-1">
        {action === 'apply' ? (
          <span>
            <b>Demo data added.</b>{' '}
            {summary(report.modules.map((m) => ({ module: m.module, count: m.created }))) ??
              'Nothing new.'}
          </span>
        ) : kept.length === 0 ? (
          <span>
            <b>Demo data removed.</b> <span>Nothing was kept.</span>
          </span>
        ) : (
          <>
            <span>
              <b>Demo data removed.</b> These items were kept because people edited them:
            </span>
            <ul className="m-0 ml-[18px] p-0">
              {kept.map((m) => (
                <li key={m.module}>{counted(m.kept, m.module)} kept: edited by people</li>
              ))}
            </ul>
            <span>Delete them yourself if you do not need them.</span>
          </>
        )}
        {problems.map((m) => (
          <span key={m.module}>
            {label(m.module)}: {m.error ?? m.skipped}
          </span>
        ))}
      </span>
    </AuthNote>
  );
}

/**
 * The demo dataset of Admin > Instance (mockup `demoCard`): what each module holds now
 * (`GET /admin/demo`), Apply and Remove, and the report the server answers with. Remove takes out
 * everything nobody edited and the report lists what it kept. Needs a recent sign-in.
 */
export function DemoCard() {
  const { api } = useShellServices();
  const demo = useQuery(setupDemoQuery(api));
  const change = useChangeDemo();
  const [last, setLast] = useState<{ report: DemoReport; action: Action } | null>(null);
  const [error, setError] = useState<string | null>(null);

  const needsStepUp = isStepUpRequired(change.error);
  const modules = demo.data?.modules ?? [];
  const held = modules.reduce((n, m) => n + m.tagged, 0);
  const status =
    held > 0 ? (
      <Pill variant="run">Applied</Pill>
    ) : last?.action === 'remove' ? (
      <Pill variant="done">Removed</Pill>
    ) : (
      <Pill variant="draft">Not applied</Pill>
    );

  // Every sample belongs to a plugin: without any there is nothing to add.
  if (demo.data && modules.length === 0) return null;

  const run = (action: Action) => {
    setError(null);
    change.mutate(action, {
      onSuccess: (report) => {
        setLast({ report, action });
      },
      onError: (failure) => {
        if (!isStepUpRequired(failure)) {
          setError(writeErrorMessage(failure, `${action} demo data`));
        }
      },
    });
  };

  return (
    <Panel title="Demo dataset" tools={demo.data ? status : null}>
      {demo.isPending && <LoadingState label="Loading the demo dataset" />}
      {demo.isError && (
        <div className="p-3.5">
          {isStepUpRequired(demo.error) ? (
            <StepUpPrompt />
          ) : (
            <ErrorState
              title="Couldn't load the demo dataset"
              onRetry={() => {
                void demo.refetch();
              }}
            />
          )}
        </div>
      )}
      {demo.data && (
        <div className="flex flex-col gap-3.5 px-3.5 pt-3 pb-3.5">
          <p className="m-0 text-[12px] text-fg-2">
            Fictional tasks, notes, meetings, a board and companies, tagged &quot;Sample&quot;, to
            look around with. Remove takes out everything nobody edited.
          </p>
          <Table label="Demo dataset by module" columns={['Module', 'Present now']}>
            {modules.map((m) => (
              <tr key={m.module}>
                <td>{label(m.module)}</td>
                <td className="font-mono tabular-nums">{m.enabled ? m.tagged : 'Module is off'}</td>
              </tr>
            ))}
          </Table>
          {last === null ? null : <Report report={last.report} action={last.action} />}
          {error === null || needsStepUp ? null : <AuthError>{error}</AuthError>}
          {needsStepUp ? <StepUpPrompt onDismiss={change.reset} /> : null}
          <div className="flex gap-2">
            {held > 0 ? (
              <Button
                disabled={change.isPending}
                onClick={() => {
                  run('remove');
                }}
              >
                Remove demo data
              </Button>
            ) : (
              <Button
                variant="primary"
                disabled={change.isPending}
                onClick={() => {
                  run('apply');
                }}
              >
                Apply demo data
              </Button>
            )}
          </div>
        </div>
      )}
    </Panel>
  );
}
