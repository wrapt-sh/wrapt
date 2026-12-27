import { Button, Icon, Pill } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouterState } from '@tanstack/react-router';
import { Lock, X } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { passkeysQuery } from '@/shell/account/passkeys/queries';
import { useStepUp } from '@/shell/auth/StepUp';
import { assignLocation } from '@/shell/integrations/location';
import type { AuthOptions } from '@/shell/onboarding/public/auth-api';
import { AuthNote } from '@/shell/onboarding/public/AuthCard';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { formatDate, formatDateTime } from '../format';
import { AccountCard } from './AccountCard';
import {
  isLastSignInMethod,
  startLink,
  unlinkIdentity,
  type LinkedIdentity,
  type SignInMethods,
} from './api';
import { PasskeysRow } from './PasskeysRow';
import { signInMethodsQuery } from './queries';

const MARK =
  'grid size-[26px] flex-none place-items-center rounded-[7px] border border-line bg-sunken text-xs font-semibold text-fg-2';

function MethodRow({
  mark,
  title,
  sub,
  right,
  below,
}: {
  mark: ReactNode;
  title: string;
  sub: string;
  right?: ReactNode;
  below?: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center gap-3 rounded-md border border-line px-3 py-2.5">
      <span aria-hidden="true" className={MARK}>
        {mark}
      </span>
      <div className="flex min-w-0 flex-1 flex-col">
        <b className="font-medium">{title}</b>
        <span className="text-sm text-fg-2">{sub}</span>
      </div>
      {right}
      {below}
    </div>
  );
}

const markOf = (identity: { preset?: string | null | undefined; provider_name: string }): string =>
  identity.preset === 'google' ? 'G' : identity.provider_name.slice(0, 2);

/**
 * The ways in the person has (ADR-0120 section 3): the password while it is on and set, each linked
 * identity, registered passkeys while the passkey method is on, and the email link for everyone
 * while it is on (the instance can send mail).
 */
const usableCount = (
  methods: SignInMethods,
  extra: { passkeys: boolean; emailLink: boolean },
): number =>
  (methods.password.enabled && methods.password.set ? 1 : 0) +
  methods.identities.length +
  (extra.passkeys ? 1 : 0) +
  (extra.emailLink ? 1 : 0);

/** `GET /auth/options`, read for the email link flag; anonymous, so any signed-in person may. */
const optionsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<AuthOptions>({
    module: 'shell',
    name: 'account-sign-in-options',
    // The aux query takes the raw result (the data layer unwraps it), as `passkeysQuery` does.
    fetch: (signal) => api.request<AuthOptions>('GET', '/auth/options', { signal }),
  }),
  staleTime: 0,
});

/**
 * Settings > My account, Sign-in methods (ADR-0120 section 3, plan D2 and D4): the password, each
 * linked provider (by its name, never an id), the providers that can still be linked and the
 * passkeys row (shown while the passkey method is on). Linking sends the browser to the provider
 * (`POST ...:link`, then the returned `start_url`); the callback comes back with `?linked=1`.
 * Unlinking asks first; a refusal because it is the only way in says so. Link and unlink need a
 * recent sign-in (the shared prompt).
 */
export function MethodsCard() {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const query = useQuery(signInMethodsQuery(api));
  const passkeys = useQuery(passkeysQuery(api));
  const options = useQuery(optionsQuery(api));
  const stepUp = useStepUp();
  const search = useRouterState({ select: (s) => s.location.searchStr });
  const [bannerOff, setBannerOff] = useState(false);
  const [confirming, setConfirming] = useState<string>();
  const [refused, setRefused] = useState<string>();
  const [failure, setFailure] = useState<string>();

  const link = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((slug: string) => startLink(api, slug)),
  });
  const unlink = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((id: string) => unlinkIdentity(api, id)),
  });

  const key = signInMethodsQuery(api).queryKey;
  const clear = () => {
    setRefused(undefined);
    setFailure(undefined);
    stepUp.dismiss();
  };

  const startLinking = (slug: string) => {
    clear();
    link.mutate(slug, {
      onSuccess: (started) => {
        assignLocation(started.start_url);
      },
      onError: (error) => {
        if (stepUp.handle(error)) return;
        setFailure(writeErrorMessage(error, 'start linking'));
      },
    });
  };

  const unlinking = (identity: LinkedIdentity) => {
    clear();
    unlink.mutate(identity.id, {
      onSuccess: () => {
        setConfirming(undefined);
        queryClient.setQueryData<SignInMethods>(key, (old) =>
          old ? { ...old, identities: old.identities.filter((i) => i.id !== identity.id) } : old,
        );
        void queryClient.invalidateQueries({ queryKey: key });
      },
      onError: (error) => {
        setConfirming(undefined);
        if (stepUp.handle(error)) return;
        if (isLastSignInMethod(error)) setRefused(identity.id);
        else setFailure(writeErrorMessage(error, 'unlink the sign-in method'));
      },
    });
  };

  const methods = query.data;
  const showLinked = new URLSearchParams(search).get('linked') === '1' && !bannerOff;
  const count = methods
    ? usableCount(methods, {
        passkeys: passkeys.data?.enabled === true && passkeys.data.items.length > 0,
        emailLink: options.data?.magic_link === true,
      })
    : 0;

  return (
    <AccountCard
      title="Sign-in methods"
      hint={methods ? `${String(count)} ${count === 1 ? 'method' : 'methods'} in use` : undefined}
    >
      {query.isPending && <LoadingState label="Loading your sign-in methods" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load your sign-in methods"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {showLinked && (
        <div
          role="status"
          className="flex items-center gap-2 rounded-[7px] bg-sunken px-3 py-[9px] text-[12.5px]"
        >
          <span className="flex-1">
            <b>Sign-in method linked.</b> You can now sign in with it.
          </span>
          <Button
            variant="ghost"
            size="sm"
            aria-label="Dismiss"
            onClick={() => {
              setBannerOff(true);
            }}
          >
            <Icon icon={X} size={14} />
          </Button>
        </div>
      )}
      {stepUp.prompt}
      {failure === undefined ? null : (
        <p role="alert" className="text-md text-bad-ink">
          {failure}
        </p>
      )}
      {methods && (
        <>
          <div className="flex flex-col gap-2">
            <MethodRow
              mark={<Icon icon={Lock} size={14} />}
              title="Password"
              sub={
                !methods.password.enabled
                  ? 'Turned off by an admin'
                  : methods.password.set
                    ? `Set, changed ${formatDate(methods.password.changed_at, 'date unknown')}`
                    : 'No password yet'
              }
              right={
                !methods.password.enabled ? (
                  <Pill variant="draft">Off</Pill>
                ) : methods.password.set ? (
                  <Pill variant="run">In use</Pill>
                ) : (
                  <Pill variant="draft">Not set</Pill>
                )
              }
            />
            {methods.identities.map((identity) => (
              <div key={identity.id} className="flex flex-col gap-2">
                <MethodRow
                  mark={markOf(identity)}
                  title={identity.provider_name}
                  sub={`Linked ${formatDate(identity.linked_at)} · last used ${formatDateTime(identity.last_login_at, 'never')}`}
                  right={
                    confirming === identity.id ? undefined : (
                      <WriteGate>
                        {(disabled) => (
                          <Button
                            size="sm"
                            disabled={disabled || unlink.isPending}
                            aria-label={`Unlink ${identity.provider_name}`}
                            onClick={() => {
                              clear();
                              setConfirming(identity.id);
                            }}
                          >
                            Unlink
                          </Button>
                        )}
                      </WriteGate>
                    )
                  }
                  below={
                    confirming === identity.id ? (
                      <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
                        <span>{`Unlink ${identity.provider_name}? You will no longer sign in with it.`}</span>
                        <WriteGate>
                          {(disabled) => (
                            <Button
                              size="sm"
                              disabled={disabled || unlink.isPending}
                              onClick={() => {
                                unlinking(identity);
                              }}
                            >
                              Unlink
                            </Button>
                          )}
                        </WriteGate>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => {
                            setConfirming(undefined);
                          }}
                        >
                          Cancel
                        </Button>
                      </div>
                    ) : undefined
                  }
                />
                {refused === identity.id && (
                  <AuthNote tone="warn" role="status">
                    <b>This is your only way to sign in.</b> Set a password or link another provider
                    first.
                  </AuthNote>
                )}
              </div>
            ))}
            <PasskeysRow
              enabled={passkeys.data?.enabled === true}
              {...(passkeys.data === undefined ? {} : { count: passkeys.data.items.length })}
            />
          </div>
          {methods.linkable.length > 0 ? (
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-sm text-fg-2">Link another way to sign in</span>
              {methods.linkable.map((provider) => (
                <WriteGate key={provider.slug}>
                  {(disabled) => (
                    <Button
                      size="sm"
                      disabled={disabled || link.isPending}
                      onClick={() => {
                        startLinking(provider.slug);
                      }}
                    >
                      <span
                        aria-hidden="true"
                        className="mr-1.5 inline-grid size-4 place-items-center rounded-full bg-sunken text-[9.5px] font-bold"
                      >
                        {markOf({ preset: provider.preset, provider_name: provider.display_name })}
                      </span>
                      Link {provider.display_name}
                    </Button>
                  )}
                </WriteGate>
              ))}
            </div>
          ) : (
            <span className="text-sm text-fg-2">Every available provider is linked.</span>
          )}
        </>
      )}
    </AccountCard>
  );
}
