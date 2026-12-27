import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Icon, Pill, Switch } from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { Server } from 'lucide-react';
import { useState } from 'react';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import type { StepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { setProviderEnabled, type ProviderList, type ProviderView } from '@/shell/setup/panel-api';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Note } from '../plugins/marketplace-ui';
import { Panel, Table } from '../system/shared';
import { isLastWayIn } from './api';
import { providersQuery, refreshSignIn } from './queries';

const TAG =
  'inline-flex h-5 items-center gap-1 rounded-[5px] bg-sunken px-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

function Credentials({ provider }: { provider: ProviderView }) {
  if (provider.kind === 'password') return <span className="text-fg-2">Stored in the app</span>;
  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      {provider.credential_source === 'config' ? (
        <span className={TAG}>
          <Icon icon={Server} size={12} />
          Server environment
        </span>
      ) : (
        <span>Stored in the app</span>
      )}
      {!provider.has_secret && <Pill variant="rec">No secret</Pill>}
    </span>
  );
}

/**
 * The providers table of Admin > Sign-in (mockup `providerTable`): name and slug, kind, preset,
 * where the credentials come from, and a switch. Rows come in sign-in page order. Turning a provider
 * off is refused by the server when it is the last way to sign in (`409
 * last_sign_in_method_instance`); the reason is shown under the header. A provider without a
 * secret cannot be turned on: the drawer opens for the secret instead. The password row's switch
 * is fixed (password sign-in is part of Admin > System). Every other row has a Test button that
 * opens the drawer with the result (OS6g-3).
 */
export function ProviderTable({
  providers,
  stepUp,
  onOpen,
  onTest,
}: {
  providers: readonly ProviderView[];
  stepUp: StepUp;
  /** Opens the drawer on a provider, with a line saying why. */
  onOpen: (provider: ProviderView, notice?: string) => void;
  /** Opens the drawer on a provider and runs its test (OS6g-3). */
  onTest: (provider: ProviderView) => void;
}) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const write = useWriteState();
  const testGate = useWriteState({ maintenanceExempt: true });
  const [refused, setRefused] = useState<string | undefined>(undefined);
  const [failure, setFailure] = useState<string | undefined>(undefined);
  const toggle = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((change: { provider: ProviderView; enabled: boolean }) =>
      setProviderEnabled(api, change.provider, change.enabled, newIdempotencyKey()),
    ),
  });

  const sorted = [...providers].sort((a, b) => a.display_order - b.display_order);
  const enabled = sorted.filter((p) => p.enabled).length;
  const passwordOn = sorted.some((p) => p.kind === 'password' && p.enabled);
  const stays = refused === undefined ? undefined : sorted.find((p) => p.id === refused);

  const flip = (provider: ProviderView, next: boolean) => {
    setRefused(undefined);
    setFailure(undefined);
    if (next && !provider.has_secret && provider.credential_source === 'database') {
      onOpen(provider, 'Add the client secret before you turn this provider on.');
      return;
    }
    toggle.mutate(
      { provider, enabled: next },
      {
        onSuccess: (updated) => {
          stepUp.dismiss();
          queryClient.setQueryData<ProviderList>(providersQuery(api).queryKey, (old) =>
            old
              ? { ...old, items: old.items.map((p) => (p.id === updated.id ? updated : p)) }
              : old,
          );
          refreshSignIn(api);
        },
        onError: (error) => {
          if (stepUp.handle(error)) return;
          if (isLastWayIn(error)) setRefused(provider.id);
          else setFailure(writeErrorMessage(error, `switch ${provider.display_name} on or off`));
          refreshSignIn(api);
        },
      },
    );
  };

  return (
    <Panel
      title="Providers"
      tools={
        <span className="text-sm text-fg-2">
          {enabled} enabled of {sorted.length} · Password sign-in is {passwordOn ? 'on' : 'off'}
        </span>
      }
    >
      {stays && (
        <div className="px-3.5 pt-3">
          <Note tone="warn" alert>
            <b>{stays.display_name} stays on.</b> It is the last way to sign in: password sign-in is
            off and no other provider is enabled. Turn another method on first.
          </Note>
        </div>
      )}
      {failure !== undefined && (
        <p role="alert" className="px-3.5 pt-3 text-md text-bad-ink">
          {failure}
        </p>
      )}
      <Table label="Providers" columns={['Provider', 'Kind', 'Preset', 'Credentials', 'Enabled']}>
        {sorted.map((provider) => {
          const locked = provider.kind === 'password';
          const unusable =
            !provider.enabled && provider.credential_source === 'config' && !provider.has_secret;
          return (
            <tr key={provider.id}>
              <td>
                {locked ? (
                  <span className="font-medium">{provider.display_name}</span>
                ) : (
                  <button
                    type="button"
                    className="cursor-pointer text-left font-medium hover:underline"
                    onClick={() => {
                      onOpen(provider);
                    }}
                  >
                    {provider.display_name}
                  </button>
                )}
                <div className="font-mono text-2xs text-fg-3">{provider.slug}</div>
              </td>
              <td>{provider.kind}</td>
              <td>
                {provider.preset ? (
                  <span className={TAG}>{provider.preset}</span>
                ) : (
                  <span className="text-fg-3">–</span>
                )}
              </td>
              <td>
                <Credentials provider={provider} />
              </td>
              <td className="text-right">
                {provider.kind === 'oidc' && (
                  <Button
                    size="sm"
                    className="mr-2"
                    aria-label={`Test ${provider.display_name}`}
                    disabled={testGate.disabled}
                    onClick={() => {
                      onTest(provider);
                    }}
                  >
                    Test
                  </Button>
                )}
                <Switch
                  aria-label={`${provider.enabled ? 'Disable' : 'Enable'} ${provider.display_name}`}
                  checked={provider.enabled}
                  disabled={locked || unusable || toggle.isPending || write.disabled}
                  onCheckedChange={(next) => {
                    flip(provider, next);
                  }}
                />
              </td>
            </tr>
          );
        })}
      </Table>
    </Panel>
  );
}
