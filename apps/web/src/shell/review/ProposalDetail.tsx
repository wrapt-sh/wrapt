import { Button, Pill } from '@wrapt/ui';
import { toApiError } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { Suspense, type ReactNode } from 'react';
import { EntityChip } from '@/shell/entity/EntityChip';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState, NoAccessState, NotFoundState } from '@/shell/states/States';
import { ProposalMarkdown } from './ProposalMarkdown';
import { proposalQuery, proposalRefetchInterval, type Proposal } from './api';
import { classLabels, outcomeLabels, stateLabels } from './labels';
import { isOutreach, outcomeOf } from './model';
import { Attribution } from './Attribution';
import { DiffView } from './DiffView';
import { GuardResults } from './GuardResults';
import { ProposalActions } from './ProposalActions';
import { ProposalRecords } from './ProposalRecords';
import { Sources } from './Sources';
import { useDelayedLoading } from './use-delayed-loading';

/**
 * The change itself: a module's own preview of the proposal's kind (`ModuleManifest.proposals`,
 * handed the proposal key) or the generic diff of its class.
 */
function ProposalChange({
  proposalKey,
  proposal,
  actions,
}: {
  proposalKey: string;
  proposal: Proposal;
  actions: ReactNode;
}) {
  const { registry, user, features } = useShellServices();
  if (isOutreach(proposal))
    return (
      <DiffView key={proposalKey} diff={proposal.diff} proposal={proposal}>
        {actions}
      </DiffView>
    );
  const Custom = registry
    .visibleModules({ role: user.role, features })
    .find((module) => module.proposals?.[proposal.kind])?.proposals?.[proposal.kind];
  if (!Custom || proposal.redacted) return <DiffView key={proposalKey} diff={proposal.diff} />;
  return (
    <Suspense fallback={<DiffView key={proposalKey} diff={proposal.diff} />}>
      <Custom key={proposal.version} id={proposalKey} />
    </Suspense>
  );
}

export function ProposalDetail({
  proposalKey,
  onClose,
}: {
  proposalKey: string;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const query = useQuery({
    ...proposalQuery(api, proposalKey),
    refetchInterval: (query) =>
      query.state.status === 'error' || !query.state.data
        ? false
        : proposalRefetchInterval(query.state.data),
  });
  const loading = useDelayedLoading(query.isPending);
  const error = query.isError ? toApiError(query.error) : undefined;
  const p = query.data;
  const mailOn = usePluginEnabled('mail');
  // An `outreach.send` proposal while Mail is off: plain text, no card, no actions (PL7).
  const mailOff = !mailOn && !!p && !query.isError && isOutreach(p);
  // The email card holds its own actions (mockup `mlReviewPage`); every other proposal's follow the detail.
  const inCard = !!p && !query.isError && isOutreach(p) && !mailOff;
  const actions = (
    <ProposalActions proposalKey={proposalKey} proposal={p} queryError={query.isError} />
  );
  return (
    <section aria-label="Proposal detail" className="flex min-w-0 flex-col gap-4 p-5">
      <div className="flex items-center justify-between gap-2">
        <h2 className="text-lg font-semibold">{proposalKey}</h2>
        <Button size="sm" variant="ghost" onClick={onClose}>
          Close
        </Button>
      </div>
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
            <div className="flex flex-wrap items-center gap-2 text-sm">
              <Pill>{stateLabels[p.state]}</Pill>
              {p.test && <Pill>Test</Pill>}
              {p.stale_at && <Pill>Stale</Pill>}
              <span className="text-fg-2">{classLabels[p.class]}</span>
              <span className="font-mono text-fg-3">{p.kind}</span>
              {p.class === 'entity_create' && p.diff?.class === 'entity_create' ? (
                <span>New {p.diff.entity_kind}</span>
              ) : (
                p.target_ref && <EntityChip refId={p.target_ref} />
              )}
              {p.applied?.created_ref && <EntityChip refId={p.applied.created_ref} />}
            </div>
            {(p.op != null ||
              p.state === 'approved' ||
              (p.state === 'pending' && p.decided_by === 'policy')) && (
              <p role="status" className="text-md font-medium">
                {outcomeLabels[outcomeOf(p)]}
              </p>
            )}
            {p.test && (
              <p className="rounded-md border border-line-2 bg-sunken p-3 text-sm">
                Test proposal: recorded only by a test run; it can't be approved or applied
              </p>
            )}
            {p.stale_at && (
              <p className="rounded-md border border-line-2 bg-sunken p-3 text-sm">
                Review again: the target changed since this proposal was made.
              </p>
            )}
            <Attribution proposal={p} />
            {p.redacted ? (
              <p className="rounded-md border border-line-2 bg-sunken p-3 text-sm">
                Some details are hidden because they include data you can't access
              </p>
            ) : (
              <>
                {p.rationale_md && <ProposalMarkdown markdown={p.rationale_md} />}
                <Sources sources={p.sources} />
                {typeof p.confidence === 'number' && (
                  <p className="text-sm text-fg-2">Confidence: {Math.round(p.confidence * 100)}%</p>
                )}
                <GuardResults value={p.policy_outcome} />
              </>
            )}
            {mailOff ? (
              <p className="text-md text-fg-2">Mail is not available</p>
            ) : (
              <ProposalChange
                key={proposalKey}
                proposalKey={proposalKey}
                proposal={p}
                actions={actions}
              />
            )}
            <ProposalRecords proposal={p} />
          </>
        )
      )}
      {!inCard && !mailOff && actions}
    </section>
  );
}
