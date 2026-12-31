import { Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { setupInstanceQuery, setupStepsQuery } from '@/shell/setup/queries';
import { formatDate } from '@/shell/settings/format';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteNote } from '@/shell/states/WriteGate';
import { ChecklistList } from './ChecklistList';
import { DemoCard } from './DemoCard';

/**
 * Admin > Instance (OS6g-2, ADR-0120 section 9, mockup `instanceBody`): where setup stands (the
 * instance name, complete or pending), the setup checklist with Open, Dismiss and Reopen, and the
 * demo dataset. The checklist is setup's own list, so a step finished or skipped in either
 * place shows here.
 */
export function InstanceSection() {
  const { api } = useShellServices();
  const steps = useQuery(setupStepsQuery(api));
  const instance = useQuery(setupInstanceQuery(api));
  const stepUp = useStepUp();

  const list = steps.data?.items.filter((s) => s.id !== 'admin') ?? [];
  const todo = list.filter((s) => s.state === 'todo').length;
  const dismissed = list.filter((s) => s.state === 'dismissed').length;
  const complete = instance.data?.setup_state === 'complete';
  const completedAt = instance.data?.completed_at ?? null;
  const completedBy = instance.data?.completed_by?.display_name;
  // OS6g-3 (mockup `instanceBody`): when, and by whom if it was recorded.
  const finished =
    completedAt === null
      ? 'Setup has finished.'
      : completedBy === undefined
        ? `Set up on ${formatDate(completedAt)}. Who finished setup was not recorded.`
        : `Set up on ${formatDate(completedAt)} by ${completedBy}.`;

  return (
    <SectionFrame
      title="Instance"
      lead={
        __WRAPT_CORE__
          ? 'Where setup stands and what is still to do.'
          : 'Where setup stands, what is still to do, and the sample data for looking around.'
      }
    >
      <WriteNote />
      {stepUp.prompt}
      {instance.data && (
        <section
          aria-label="Setup status"
          className="flex flex-col gap-1 rounded-md border border-line bg-surface px-3.5 py-3"
        >
          <div className="flex flex-wrap items-center gap-2 text-md font-medium">
            <span>{instance.data.name}</span>
            <Pill variant={complete ? 'run' : 'idle'}>
              {complete ? 'Setup complete' : 'Setup pending'}
            </Pill>
          </div>
          <p className="m-0 text-[12px] text-fg-2">
            {complete ? finished : 'Setup has not finished. Open the setup screen to continue.'}{' '}
            {todo} to do{dismissed > 0 ? `, ${String(dismissed)} dismissed` : ''}.
          </p>
        </section>
      )}
      {instance.isError && (
        <ErrorState
          title="Couldn't load the instance"
          onRetry={() => {
            void instance.refetch();
          }}
        />
      )}
      {steps.isPending && <LoadingState label="Loading the checklist" />}
      {steps.isError && (
        <ErrorState
          title="Couldn't load the checklist"
          onRetry={() => {
            void steps.refetch();
          }}
        />
      )}
      {steps.data && <ChecklistList steps={steps.data.items} stepUp={stepUp} />}
      <DemoCard />
    </SectionFrame>
  );
}
