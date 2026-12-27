import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { appLocation } from '@/boot/location';
import { useStepUp } from '@/shell/auth/StepUp';
import { CreateAccountCard } from '@/shell/account/CreateAccountCard';
import { useShellServices } from '@/shell/services';
import { setupInstanceQuery } from '@/shell/setup/queries';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteNote } from '@/shell/states/WriteGate';
import { SectionFrame } from '../SectionFrame';
import type { MoveAction, MoveAttempt } from './api';
import { CancelDialog, SwitchDialog } from './Dialogs';
import { EstimateCard, PauseCards } from './EstimateCard';
import { KeysCard } from './KeysCard';
import { LinksCard, SwitchCard } from './LinksCard';
import { MoveFailed, MoveProgress, MoveSteps } from './MoveProgress';
import {
  MOVE_RETURN,
  moveChecksQuery,
  moveErrorMessage,
  moveLinksQuery,
  moveViewQuery,
  useConnect,
  useDeactivate,
  useDecideThread,
  useMoveAction,
  useRefreshLinks,
  useSwitch,
  useTestProvider,
} from './queries';
import { MoveStart } from './MoveStart';
import { RunnersCard, ToComputerPanels } from './ChecksExtras';
import { SignInCheck } from './SignInCheck';
import { TargetCard } from './TargetCard';
import { Note } from './ui';
import { WorktreeCheck } from './WorktreeCheck';

const LEAD =
  'Move this Wrapt, with its people, files and threads, to a server you run. It takes one move and about as long as the estimate.';

/** `Settings > Move Wrapt` (OV4f, ADR-0125): administrators only; everyone else is told so. */
export function MoveSection() {
  const { user } = useShellServices();
  if (user.role !== 'admin') {
    return (
      <SectionFrame title="Move Wrapt">
        <p className="text-md text-fg-2">Only an administrator can move Wrapt.</p>
      </SectionFrame>
    );
  }
  return <MoveAdmin />;
}

type Dialog = 'cancel' | 'switch' | null;

/** The section's frame in Settings. */
function Frame({ lead, children }: { lead?: string; children: ReactNode }) {
  return (
    <SectionFrame title="Move Wrapt" {...(lead === undefined ? {} : { lead })}>
      {children}
    </SectionFrame>
  );
}

/**
 * The move itself: the first state, the checks, the progress and the switch.
 */
function MoveAdmin() {
  const { api } = useShellServices();
  const stepUp = useStepUp();
  const instance = useQuery(setupInstanceQuery(api));
  const view = useQuery(moveViewQuery(api));
  const attempt: MoveAttempt | null = view.data?.attempt ?? null;
  const state = attempt?.state;
  const [waiting, setWaiting] = useState<string | null>(null);
  const checks = useQuery({
    ...moveChecksQuery(api),
    enabled: state === 'draft',
    // A provider test finishes in another tab: read the checks again until it has passed.
    refetchInterval: waiting === null ? false : 3_000,
  });
  const links = useQuery({ ...moveLinksQuery(api), enabled: state === 'ready' });

  const connect = useConnect();
  const action = useMoveAction();
  const test = useTestProvider();
  const decide = useDecideThread();
  const deactivate = useDeactivate();
  const refresh = useRefreshLinks();
  const switchOver = useSwitch();

  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [keep, setKeep] = useState(true);
  const [blockedLink, setBlockedLink] = useState<string | null>(null);

  const busy =
    connect.isPending ||
    action.isPending ||
    test.isPending ||
    decide.isPending ||
    deactivate.isPending ||
    refresh.isPending ||
    switchOver.isPending;

  /** `onError` of a write: the step-up prompt, or one sentence naming what failed. */
  const fail =
    (what: string, closeDialog = true) =>
    (e: unknown) => {
      if (closeDialog) setDialog(null);
      if (!stepUp.handle(e)) setError(moveErrorMessage(e, what));
    };
  const ok = () => {
    setError(null);
    stepUp.dismiss();
  };

  const waitingId =
    waiting !== null && checks.data?.sign_in.providers.some((p) => p.id === waiting && !p.tested)
      ? waiting
      : null;

  if (view.isPending || instance.isPending) return <LoadingState label="Loading the move" />;
  if (view.isError) {
    return (
      <Frame>
        <ErrorState
          title="Couldn't load the move"
          onRetry={() => {
            void view.refetch();
          }}
        >
          Check your connection and try again.
        </ErrorState>
      </Frame>
    );
  }

  const run = (path: MoveAction, what: string) => {
    action.mutate(path, {
      onSuccess: () => {
        ok();
        setDialog(null);
      },
      onError: fail(what),
    });
  };

  let body: ReactNode;
  if (attempt === null || state === 'cancelled' || state === 'moved') {
    body =
      instance.data?.local_mode === true ? (
        <>
          <Note tone="warn">
            Create your account first. Moving needs an account; this ends the no-account mode.
          </Note>
          <CreateAccountCard />
        </>
      ) : (
        <MoveStart
          ctx={{ busy, returnTo: MOVE_RETURN, ok, fail }}
          awaiting={view.data.awaiting}
          onConnect={(link, homeNetwork) => {
            connect.mutate(
              { setup_link: link, ...(homeNetwork ? { home_network: true } : {}) },
              {
                onSuccess: ok,
                onError: fail('connect to the server'),
              },
            );
          }}
        />
      );
  } else if (state === 'draft') {
    body = (
      <>
        {attempt.target == null ? null : (
          <TargetCard
            target={attempt.target}
            busy={busy}
            onRelease={() => {
              run('/api/v1/admin/move/target:release', 'release the server');
            }}
          />
        )}
        {checks.isPending ? <LoadingState label="Checking" /> : null}
        {checks.isError ? (
          <ErrorState
            title="Couldn't run the checks"
            onRetry={() => {
              void checks.refetch();
            }}
          >
            Check your connection and try again.
          </ErrorState>
        ) : null}
        {checks.data ? (
          <>
            <SignInCheck
              signIn={checks.data.sign_in}
              origin={checks.data.target_origin}
              busy={busy}
              waitingProvider={waitingId}
              onDeactivate={(id) => {
                deactivate.mutate(id, { onSuccess: ok, onError: fail('deactivate this person') });
              }}
              onTest={(id) => {
                test.mutate(id, {
                  onSuccess: (result) => {
                    ok();
                    setWaiting(id);
                    // The address is the provider's own, but only a web address is ever opened.
                    if (!/^https?:\/\//.test(result.authorize_url)) return;
                    // `noopener` as a feature would make `open` answer null, hiding a blocked tab.
                    const opened = window.open(result.authorize_url, '_blank');
                    if (opened !== null) opened.opener = null;
                    setBlockedLink(opened === null ? result.authorize_url : null);
                  },
                  onError: fail('start the test'),
                });
              }}
            />
            {blockedLink === null ? null : (
              <Note>
                Your browser blocked the new tab.{' '}
                <a
                  href={blockedLink}
                  target="_blank"
                  rel="noreferrer"
                  className="text-accent-ink underline underline-offset-2"
                >
                  Open the provider sign-in
                </a>
              </Note>
            )}
            <WorktreeCheck
              worktree={checks.data.worktree}
              busy={busy}
              onDecide={(key, decision) => {
                decide.mutate({ key, decision }, { onSuccess: ok, onError: fail('save that') });
              }}
            />
            <KeysCard keys={checks.data.keys} />
            <PauseCards checks={checks.data} />
            {checks.data.runners == null ? null : <RunnersCard runners={checks.data.runners} />}
            {checks.data.to_computer == null ? null : (
              <ToComputerPanels toComputer={checks.data.to_computer} />
            )}
            <EstimateCard
              checks={checks.data}
              busy={busy}
              onStart={() => {
                run('/api/v1/admin/move:start', 'start the move');
              }}
            />
          </>
        ) : null}
      </>
    );
  } else if (state === 'failed') {
    body = (
      <MoveFailed
        attempt={attempt}
        busy={busy}
        onRetry={() => {
          run('/api/v1/admin/move:retry', 'retry the move');
        }}
        onCancel={() => {
          setDialog('cancel');
        }}
      />
    );
  } else if (state === 'ready') {
    body = (
      <>
        <Note>
          <b>The server has everything and checked every key.</b> Nothing has switched yet.
        </Note>
        <MoveSteps steps={attempt.steps} />
        {links.isPending ? <LoadingState label="Loading the links" /> : null}
        {links.isError ? (
          <ErrorState
            title="Couldn't load the links"
            onRetry={() => {
              void links.refetch();
            }}
          >
            Check your connection and try again.
          </ErrorState>
        ) : null}
        {links.data ? (
          <LinksCard
            links={links.data.links}
            busy={busy}
            onRefresh={() => {
              refresh.mutate(undefined, { onSuccess: ok, onError: fail('refresh the links') });
            }}
          />
        ) : null}
        <SwitchCard
          keep={keep}
          busy={busy}
          onKeep={setKeep}
          onSwitch={() => {
            setDialog('switch');
          }}
        />
        <div>
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => {
              setDialog('cancel');
            }}
          >
            Cancel the move
          </Button>
        </div>
      </>
    );
  } else {
    body = (
      <MoveProgress
        attempt={attempt}
        busy={busy}
        onCancel={() => {
          setDialog('cancel');
        }}
      />
    );
  }

  return (
    <Frame lead={LEAD}>
      <WriteNote />
      {stepUp.prompt}
      {error !== null && dialog !== 'switch' ? <Note tone="bad">{error}</Note> : null}
      {body}
      {dialog === 'cancel' ? (
        <CancelDialog
          busy={action.isPending}
          onConfirm={() => {
            run('/api/v1/admin/move:cancel', 'cancel the move');
          }}
          onClose={() => {
            setDialog(null);
          }}
        />
      ) : null}
      {dialog === 'switch' ? (
        <SwitchDialog
          origin={attempt?.target?.origin ?? 'the new address'}
          busy={switchOver.isPending}
          error={error}
          onConfirm={() => {
            switchOver.mutate(keep, {
              onSuccess: () => {
                // This computer now answers 410 `moved`: a reload shows where Wrapt went.
                appLocation().reload();
              },
              onError: fail('switch to the new address', false),
            });
          }}
          onClose={() => {
            setDialog(null);
            setError(null);
          }}
        />
      ) : null}
    </Frame>
  );
}
