import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useShellServices } from '@/shell/services';
import { MAIL_COPY } from '../mail/copy';
import { ErrorState, LoadingState, NoAccessState, NotFoundState } from '@/shell/states/States';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import { proposalQuery, proposalRefetchInterval } from './api';
import { DecisionValidation } from './DecisionDialog';
import { readableFields } from './EditApproveDialog';
import { outcomeLabels } from './labels';
import { canRetry, identifies, OUTCOME_UNKNOWN, outcomeOf } from './model';
import { ReviewAgain, snapshotFields } from './ReviewAgain';
import { useDelayedLoading } from './use-delayed-loading';
import { useDecision } from './useDecision';

/** The Inbox keeps its failure record while this panel follows the proposal's current state. */
export function ApplyFailedPanel({ proposalKey }: { proposalKey: string }) {
  const { api, user } = useShellServices();
  const query = useQuery({
    ...proposalQuery(api, proposalKey),
    refetchInterval: (query) =>
      query.state.status === 'error' || !query.state.data
        ? false
        : proposalRefetchInterval(query.state.data),
  });
  const loading = useDelayedLoading(query.isPending);
  const decision = useDecision(proposalKey);
  const error = query.isError ? toApiError(query.error) : undefined;
  const p = query.data;
  const inaccessible = !p || query.isError || p.redacted || !identifies(p, proposalKey);
  const issue = decision.failure;
  const stale =
    issue?.problem.kind === 'stale' && issue.request.action === 'retry' ? issue : undefined;
  const fields = p ? readableFields(p) : [];
  // D6/D17: a refetch may bring the recovery version; snapshots cannot outlive access or data.
  const invalidIssue =
    !!issue &&
    (inaccessible ||
      snapshotFields(issue).some((field) => !fields.includes(field)) ||
      (stale &&
        (p.state !== 'failed' ||
          p.op != null ||
          (p.version !== stale.request.version &&
            p.version !==
              (stale.problem.kind === 'stale' ? stale.problem.recoveryVersion : undefined)))));
  if (invalidIssue) decision.clearFailure();
  const recovery = invalidIssue ? undefined : stale;
  const retryOffered = !inaccessible && canRetry(p, user);

  return (
    <section
      aria-label="Proposal application"
      className="space-y-3 rounded-md border border-line bg-sunken p-3 text-sm"
    >
      <h3 className="font-medium text-fg">Proposal {proposalKey}</h3>
      {error?.kind === 'not_found' ? (
        <NotFoundState title="Proposal not found" />
      ) : error?.kind === 'forbidden' ? (
        <NoAccessState title="You don't have access to this proposal" />
      ) : query.isError ? (
        <ErrorState
          title="Could not load proposal"
          onRetry={() => {
            void query.refetch();
          }}
        />
      ) : query.isPending ? (
        loading && <LoadingState label="Loading proposal" />
      ) : (
        p && (
          <>
            <p role="status" className="font-medium text-fg">
              {outcomeLabels[outcomeOf(p)]}
            </p>
            {p.redacted ? (
              <p>Some details are hidden because they include data you can't access</p>
            ) : (
              p.error && (
                <div className="space-y-1 text-fg-2">
                  <p className="font-mono">{p.error.code}</p>
                  <p className="whitespace-pre-wrap break-words">
                    {p.error.message ??
                      "Some details are hidden because they include data you can't access"}
                  </p>
                </div>
              )
            )}
            {!__WRAPT_CORE__ && p.error?.code === OUTCOME_UNKNOWN && (
              <p className="font-medium text-fg">{MAIL_COPY.unknownOutcome}</p>
            )}
            {recovery ? (
              <ReviewAgain
                issue={recovery}
                proposal={p}
                pending={decision.pending}
                onReject={decision.clearFailure}
                onRebase={() => {
                  const problem = recovery.problem;
                  if (
                    problem.kind !== 'stale' ||
                    !problem.currentVersion ||
                    !problem.recoveryVersion
                  )
                    return;
                  void decision.run(
                    'retry',
                    { target_version: problem.currentVersion },
                    problem.recoveryVersion,
                  );
                }}
              />
            ) : (
              retryOffered && (
                <WriteGate>
                  {(blocked) => (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={blocked || decision.pending}
                      onClick={() => {
                        void decision.run('retry', {}, p.version);
                      }}
                    >
                      Retry
                    </Button>
                  )}
                </WriteGate>
              )
            )}
            {retryOffered && <WriteNote />}
            <DecisionValidation
              message={
                !invalidIssue && issue?.problem.kind === 'validation'
                  ? (issue.problem.detail ?? 'This decision is invalid')
                  : undefined
              }
            />
          </>
        )
      )}
      <Link
        to="/inbox/$tab"
        params={{ tab: 'review' }}
        search={{ item: proposalKey }}
        className="inline-block rounded-sm text-accent-ink underline-offset-2 hover:underline"
      >
        Open proposal
      </Link>
    </section>
  );
}
