import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import type { ProviderView } from '@/shell/setup/panel-api';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteNote } from '@/shell/states/WriteGate';
import { ProviderDrawer } from './ProviderDrawer';
import { ProviderTable } from './ProviderTable';
import { providersQuery } from './queries';
import { RequestsQueue } from './RequestsQueue';
import { SignupPolicyCard } from './SignupPolicyCard';

/** The drawer being shown: a new provider, or one with a line saying why it opened. */
type Drawer = { provider: ProviderView | null; notice?: string; test?: boolean };

/**
 * Admin > Sign-in (ADR-0120 section 9, mockup `signinBody`): the providers table, the provider
 * drawer (add, edit, secret), the sign-up policy card and the requests queue. A write that needs a
 * recent sign-in shows the shared prompt here and the person repeats it. Add provider is in the
 * header.
 */
export function SignInSection() {
  const { api } = useShellServices();
  const providers = useQuery(providersQuery(api));
  const stepUp = useStepUp();
  const write = useWriteState();
  const [drawer, setDrawer] = useState<Drawer | undefined>(undefined);
  const [approvalRole, setApprovalRole] = useState<'member' | 'guest'>('member');

  return (
    <SectionFrame
      title="Sign-in"
      lead="How people sign in, who may create an account, and who is waiting to be let in."
      actions={
        <Button
          variant="primary"
          disabled={write.disabled}
          onClick={() => {
            setDrawer({ provider: null });
          }}
        >
          <Icon icon={Plus} size={14} />
          Add provider
        </Button>
      }
    >
      <WriteNote />
      {stepUp.prompt}
      {providers.isPending && <LoadingState label="Loading the providers" />}
      {providers.isError && (
        <ErrorState
          title="Couldn't load the providers"
          onRetry={() => {
            void providers.refetch();
          }}
        />
      )}
      {providers.data && (
        <ProviderTable
          providers={providers.data.items}
          stepUp={stepUp}
          onOpen={(provider, notice) => {
            setDrawer(notice === undefined ? { provider } : { provider, notice });
          }}
          onTest={(provider) => {
            setDrawer({ provider, test: true });
          }}
        />
      )}
      <SignupPolicyCard
        stepUp={stepUp}
        approvalRole={approvalRole}
        onApprovalRole={setApprovalRole}
      />
      <RequestsQueue stepUp={stepUp} defaultRole={approvalRole} />
      {drawer && (
        <ProviderDrawer
          key={drawer.provider?.id ?? 'new'}
          provider={drawer.provider}
          count={providers.data?.items.length ?? 0}
          {...(drawer.notice === undefined ? {} : { notice: drawer.notice })}
          testOnOpen={drawer.test === true}
          onClose={() => {
            setDrawer(undefined);
          }}
        />
      )}
    </SectionFrame>
  );
}
