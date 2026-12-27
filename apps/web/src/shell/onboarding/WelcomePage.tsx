import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate, useSearch } from '@tanstack/react-router';
import { useCallback, useEffect, useRef, useState } from 'react';
import { appLocation } from '@/boot/location';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { guardedMutationFn } from '@/data/write-guard';
import {
  connect,
  problemReason,
  reconnect,
  type CatalogEntry,
  type Connection,
  type WriteResult,
} from '@/shell/integrations/api';
import { ConnectDialog } from '@/shell/integrations/ConnectDialog';
import { reasonMessage } from '@/shell/integrations/format';
import { assignLocation, type Redirect } from '@/shell/integrations/location';
import { connectedToast } from '@/shell/integrations/oauth-return';
import { catalogQuery, connectionsQuery } from '@/shell/integrations/queries';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import { completeOnboarding, missingSteps, tickStep } from './api';
import { Checklist } from './Checklist';
import { isStepSettled } from './ChecklistStep';
import { providerOfStep, STEP_COPY, stepOfProvider, stepProviderName } from './copy';
import { AuthCard } from './public/AuthCard';
import { onboardingQuery } from './queries';
import type { OnboardingStep, OnboardingView } from './types';

type Errors = Readonly<Record<string, string>>;

/** Where the OAuth return of the email step lands. */
const WELCOME_PATH = '/welcome';
const SKIPPED_KEY = 'wrapt.onboarding.skipped';

/** The steps the person skipped in this browser session (sessionStorage may be unavailable). */
function readSkipped(): string[] {
  try {
    const raw = sessionStorage.getItem(SKIPPED_KEY);
    const parsed: unknown = raw === null ? [] : JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : [];
  } catch {
    return [];
  }
}
function writeSkipped(ids: readonly string[]): void {
  try {
    sessionStorage.setItem(SKIPPED_KEY, JSON.stringify(ids));
  } catch {
    // Not remembered: the step comes back as not skipped on a reload.
  }
}

/**
 * The OAuth return on `/welcome` (a thin variant of `useOAuthReturn`): re-reads the checklist,
 * hands a failure's reason to the step it belongs to, and removes the params (replace). No toast:
 * the reason shows under the step.
 */
function useWelcomeOAuthReturn(
  steps: readonly OnboardingStep[] | undefined,
  onFailed: (stepId: string, message: string) => void,
) {
  const { api } = useShellServices();
  const search: { oauth?: string; reason?: string; provider?: string; email?: string } = useSearch({
    strict: false,
  });
  const navigate = useNavigate();
  const handled = useRef(false);
  const { oauth, reason, provider, email } = search;

  useEffect(() => {
    if (oauth !== 'connected' && oauth !== 'failed') {
      handled.current = false;
      return;
    }
    if (handled.current) return;
    handled.current = true;
    void invalidateQueries({ queryKey: onboardingQuery(api).queryKey });
    void invalidateQueries({ queryKey: connectionsQuery(api).queryKey });
    if (oauth === 'connected' && email !== undefined) notify(connectedToast('Google', email));
    if (oauth === 'failed') {
      // The return names the provider (`github_user`); the note goes under its step (`github`).
      const stepId = provider === undefined ? 'google' : stepOfProvider(provider, steps);
      const failed = steps?.find((s) => s.id === stepId);
      const name =
        STEP_COPY[stepId]?.provider ?? failed?.provider_name ?? provider ?? 'The provider';
      onFailed(stepId, reasonMessage(reason, name, `${name} sign-in failed. Try again.`));
    }
    void navigate({
      to: '.',
      replace: true,
      search: (prev: Record<string, unknown>) => ({
        ...prev,
        oauth: undefined,
        reason: undefined,
        provider: undefined,
        connection: undefined,
        email: undefined,
      }),
    });
  }, [oauth, reason, provider, email, api, navigate, onFailed, steps]);
}

/** `/welcome`: the first-run checklist over `GET /api/v1/onboarding` (ADR-0109). */
export function WelcomePage({ redirect = assignLocation }: { redirect?: Redirect }) {
  const { api, onboarding } = useShellServices();
  const queryClient = useQueryClient();
  const view = useQuery(onboardingQuery(api));
  const catalog = useQuery(catalogQuery(api));
  const connections = useQuery(connectionsQuery(api));
  const [errors, setErrors] = useState<Errors>({});
  const [missing, setMissing] = useState<readonly string[]>([]);
  const [keyStep, setKeyStep] = useState<OnboardingStep | null>(null);
  const [skipped, setSkipped] = useState<readonly string[]>(readSkipped);
  const leaving = useRef(false);

  const setError = useCallback((stepId: string, message: string | undefined) => {
    setErrors((prev) => {
      if (message !== undefined) return { ...prev, [stepId]: message };
      return Object.fromEntries(Object.entries(prev).filter(([id]) => id !== stepId));
    });
  }, []);
  useWelcomeOAuthReturn(view.data?.steps, setError);

  const refresh = () => {
    void invalidateQueries({ queryKey: onboardingQuery(api).queryKey });
  };

  /** Done: not pending any more, and a full page load so everything that waited for it starts. */
  const leave = useCallback(() => {
    if (leaving.current) return;
    leaving.current = true;
    onboarding?.complete();
    appLocation().replace('/');
  }, [onboarding]);
  // Finished elsewhere (another tab, an admin): the server no longer gates this person.
  const serverState = view.data?.state;
  useEffect(() => {
    if (serverState === 'done' || serverState === 'not_required') leave();
  }, [serverState, leave]);

  const oauth = useMutation<WriteResult, Error, { step: OnboardingStep }>({
    mutationFn: guardedMutationFn((v: { step: OnboardingStep }) => {
      const key = newIdempotencyKey();
      const features = STEP_COPY[v.step.id]?.features;
      if (features) {
        // Email turns on a feature of the person's own Google connection and returns here.
        const body = { features: [...features], return_to: WELCOME_PATH };
        return typeof v.step.connection_id === 'string'
          ? reconnect(api, v.step.connection_id, body, key)
          : connect(api, { provider: 'google', scope_kind: 'user', ...body }, key);
      }
      return v.step.status === 'needs_reconnect' && typeof v.step.connection_id === 'string'
        ? reconnect(api, v.step.connection_id, {}, key)
        : connect(api, { provider: providerOfStep(v.step), scope_kind: 'user' }, key);
    }),
    retry: false,
    onSuccess: (result) => {
      if (result.kind === 'oauth') redirect(result.start.authorize_url);
      else refresh();
    },
    onError: (error, v) => {
      const name = stepProviderName(v.step);
      setError(
        v.step.id,
        reasonMessage(problemReason(error), name, writeErrorMessage(error, 'connect')),
      );
    },
  });

  const tick = useMutation<OnboardingView, Error, { step: OnboardingStep; done: boolean }>({
    mutationFn: guardedMutationFn((v: { step: OnboardingStep; done: boolean }) =>
      tickStep(api, v.step.id, v.done, newIdempotencyKey()),
    ),
    retry: false,
    onSuccess: (next) => {
      queryClient.setQueryData(onboardingQuery(api).queryKey, next);
    },
    onError: (error) => {
      notify({ title: writeErrorMessage(error, 'save that') });
    },
  });

  const complete = useMutation<OnboardingView, Error, string>({
    mutationFn: guardedMutationFn((key: string) => completeOnboarding(api, key)),
    retry: false,
    onSuccess: leave,
    onError: (error) => {
      const ids = missingSteps(error);
      if (ids) {
        // Something changed since the last read: read again and say what is missing.
        setMissing(ids);
        refresh();
        return;
      }
      notify({ title: writeErrorMessage(error, 'finish setup') });
    },
  });

  // A failed poll keeps the checklist on screen; only a first read that fails is an error.
  const data = view.data;
  if (data === undefined)
    return (
      <AuthCard wide>
        {view.isError ? (
          <ErrorState
            title="Couldn't load your checklist"
            onRetry={() => {
              void view.refetch();
            }}
          />
        ) : (
          <LoadingState label="Loading your checklist" />
        )}
      </AuthCard>
    );

  const entryOf = (step: OnboardingStep): CatalogEntry | undefined =>
    catalog.data?.find((c) => c.id === providerOfStep(step));
  const start = async (step: OnboardingStep) => {
    setError(step.id, undefined);
    // The catalog loads next to the checklist: a click that beats it waits for it.
    const entries = catalog.data ?? (await catalog.refetch()).data;
    // The email step turns on a feature of the person's own Google connection.
    const providerId = STEP_COPY[step.id]?.features ? 'google' : providerOfStep(step);
    const entry = entries?.find((c) => c.id === providerId);
    if (!entry) {
      notify({ title: "Couldn't load the connection details. Try again in a moment." });
      return;
    }
    if (entry.auth_mode === 'oauth2') oauth.mutate({ step });
    else setKeyStep(step);
  };
  const keyEntry = keyStep ? entryOf(keyStep) : undefined;
  const keyConnectionId = keyStep?.connection_id;
  const keyConnection: Connection | undefined = keyConnectionId
    ? connections.data?.find((c) => c.id === keyConnectionId)
    : undefined;
  const steps = data.steps;
  // A note goes away once its step is settled; a missing mark once the step is done.
  const shownErrors = Object.fromEntries(
    Object.entries(errors).filter(([id]) => {
      const step = steps.find((s) => s.id === id);
      return !step || !isStepSettled(step);
    }),
  );
  const stillMissing = missing.filter((id) => {
    const step = steps.find((s) => s.id === id);
    return !step || !isStepSettled(step);
  });

  return (
    <>
      <Checklist
        view={data}
        errors={shownErrors}
        missing={stillMissing}
        busy={complete.isPending}
        onAction={(step) => {
          void start(step);
        }}
        skipped={skipped}
        onSkip={(step) => {
          const next = [...skipped.filter((id) => id !== step.id), step.id];
          setSkipped(next);
          writeSkipped(next);
        }}
        onTick={(step, done) => {
          tick.mutate({ step, done });
        }}
        onContinue={() => {
          setMissing([]);
          complete.mutate(newIdempotencyKey());
        }}
      />
      {keyStep && keyEntry && (
        <ConnectDialog
          key={keyStep.id}
          entry={keyEntry}
          connection={keyConnection}
          mode={keyStep.status === 'needs_reconnect' && keyConnection ? 'reconnect' : 'connect'}
          scope="user"
          redirect={redirect}
          onClose={() => {
            setKeyStep(null);
            refresh();
          }}
        />
      )}
    </>
  );
}
