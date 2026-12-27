import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Icon, Pill, SegmentedControl } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { onboardingQuery } from '@/shell/onboarding/queries';
import { useShellServices } from '@/shell/services';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Panel, Table } from '../system/shared';
import {
  onboardingStepsQuery,
  setStepPolicy,
  type OnboardingStepList,
  type OnboardingStepRow,
  type StepPolicy,
} from './api';

const COLUMNS = ['Step', 'Owner', 'Availability', 'Requirement'];
const OPTIONS: readonly { value: StepPolicy; label: string }[] = [
  { value: 'required', label: 'Required' },
  { value: 'optional', label: 'Optional' },
  { value: 'off', label: 'Off' },
];

/** The mockup's `.tag`. */
const TAG =
  'inline-flex h-5 items-center rounded-[5px] bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

const capitalise = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

/**
 * Admin → Onboarding (OS6e, ADR-0120): every step a person may be asked to do, who owns it, whether
 * it is available on this server and its requirement: Required, Optional or Off. Admin only. A
 * change is optimistic: the row moves at once, goes back with a message when the server refuses,
 * and both this list and the checklist read again when it settles.
 */
export function OnboardingSection() {
  const { user } = useShellServices();
  if (user.role !== 'admin') return null;
  return <OnboardingPanel />;
}

function OnboardingPanel() {
  const { api, registry } = useShellServices();
  const client = useQueryClient();
  const query = useQuery(onboardingStepsQuery(api));
  const stepUp = useStepUp();
  const [error, setError] = useState<{ id: string; message: string } | null>(null);
  const listKey = onboardingStepsQuery(api).queryKey;

  const show = (id: string, policy: StepPolicy) => {
    client.setQueryData<OnboardingStepList>(listKey, (list) =>
      list ? { ...list, items: list.items.map((s) => (s.id === id ? { ...s, policy } : s)) } : list,
    );
  };

  const mutation = useMutation<
    OnboardingStepRow,
    Error,
    { step: OnboardingStepRow; policy: StepPolicy; key: string }
  >({
    mutationFn: guardedMutationFn(
      (v: { step: OnboardingStepRow; policy: StepPolicy; key: string }) =>
        setStepPolicy(api, v.step.id, v.policy, v.key),
    ),
    retry: false,
    onMutate: ({ step, policy }) => {
      show(step.id, policy);
    },
    onSuccess: () => {
      stepUp.dismiss();
      setError(null);
    },
    onError: (failure, { step }) => {
      // Back to what it was before the click; the refetch below settles anything else.
      show(step.id, step.policy);
      if (stepUp.handle(failure)) return;
      setError({
        id: step.id,
        message: writeErrorMessage(failure, `change the requirement of ${step.title}`),
      });
    },
    onSettled: () => {
      void invalidateQueries({ queryKey: listKey });
      void invalidateQueries({ queryKey: onboardingQuery(api).queryKey });
    },
  });

  const items = query.data?.items ?? [];
  const ownerName = (owner: string) =>
    registry.modules.find((m) => m.id === owner)?.label ?? capitalise(owner);
  const requiredCount = items.filter((s) => s.policy === 'required').length;

  return (
    <SectionFrame
      title="Onboarding"
      lead="The steps a new person is asked to do before they use Wrapt. Only admins can change a requirement."
    >
      {query.isPending && <LoadingState label="Loading onboarding steps" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load onboarding steps"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {query.data && items.length === 0 && (
        <EmptyState title="No onboarding steps">
          Steps appear here when a plugin adds one.
        </EmptyState>
      )}
      {items.length > 0 && (
        <>
          <Panel
            title="Onboarding steps"
            tools={<span className="text-sm text-fg-3">{requiredCount} required</span>}
          >
            <Table label="Steps" columns={COLUMNS}>
              {items.map((step) => (
                <tr key={step.id}>
                  <td className="font-medium">{step.title}</td>
                  <td>
                    <span className={TAG}>{ownerName(step.owner)}</span>
                  </td>
                  <td>
                    {step.available ? (
                      <Pill variant="run">Available</Pill>
                    ) : (
                      <Pill variant="draft">Not available</Pill>
                    )}
                  </td>
                  <td>
                    <SegmentedControl<StepPolicy>
                      label={`Requirement for ${step.title}`}
                      value={step.policy}
                      options={OPTIONS}
                      onValueChange={(policy) => {
                        if (policy === step.policy) return;
                        setError(null);
                        stepUp.dismiss();
                        mutation.mutate({ step, policy, key: newIdempotencyKey() });
                      }}
                    />
                    {error?.id === step.id && (
                      <p role="alert" className="mt-1.5 text-sm text-bad-ink">
                        {error.message}
                      </p>
                    )}
                  </td>
                </tr>
              ))}
            </Table>
          </Panel>
          {stepUp.prompt}
          <div className="flex items-start gap-2 rounded-[7px] bg-sunken px-3 py-[9px] text-[12.5px]">
            <Icon icon={Info} size={14} className="mt-px flex-none text-fg-3" />
            <span>
              Required steps must be done before a person can use Wrapt. Optional steps can be
              skipped; off steps are hidden. A new instance starts with every step optional.
              Changing a requirement does not un-onboard anyone.
            </span>
          </div>
        </>
      )}
    </SectionFrame>
  );
}
