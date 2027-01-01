import { Fragment } from 'react';
import { EntityChip } from '@/shell/entity/EntityChip';
import { fullTime, relativeTime } from '@/shell/inbox/time';
import { PersonName } from '@/shell/people/PersonName';
import { useShellServices } from '@/shell/services';
import type { Proposal } from './api';
import { IntegrationLabel } from './IntegrationLabel';
import { ProposerMark } from './ProposerMark';

export function ActorLabel({ actor }: { actor: Proposal['proposer'] }) {
  if (actor.type === 'system') return <span>{actor.component}</span>;
  if (actor.type === 'integration') return <IntegrationLabel actor={actor} />;
  if (actor.type === 'user') return <PersonName userId={actor.user_id} />;
  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      <ProposerMark agent={actor.agent} />
      <span>AI-generated</span>
      <EntityChip refId={actor.agent.ref} />
      <span>
        for <PersonName userId={actor.user_id} />
      </span>
    </span>
  );
}

export function ProposalTime({ at }: { at: string }) {
  return (
    <time dateTime={at} title={fullTime(at)}>
      {fullTime(at)} ({relativeTime(at)})
    </time>
  );
}

export function Attribution({ proposal }: { proposal: Proposal }) {
  const { user } = useShellServices();
  return (
    <div className="space-y-2 text-sm text-fg-2">
      <ActorLabel actor={proposal.proposer} />
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1">
        <dt>Created</dt>
        <dd>
          <ProposalTime at={proposal.created_at} />
        </dd>
        <dt>Expires</dt>
        <dd>
          <ProposalTime at={proposal.expires_at} />
        </dd>
        <dt>Reviewers</dt>
        <dd>
          {proposal.reviewers.length
            ? proposal.reviewers.map((id, index) => (
                <Fragment key={id}>
                  {index > 0 && ', '}
                  {id === user.id ? 'You' : <PersonName userId={id} />}
                </Fragment>
              ))
            : 'None'}
        </dd>
      </dl>
    </div>
  );
}
