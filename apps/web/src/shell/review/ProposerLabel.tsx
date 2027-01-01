import { EntityChip } from '@/shell/entity/EntityChip';
import { PersonName } from '@/shell/people/PersonName';
import type { Proposal } from './api';
import { IntegrationLabel } from './IntegrationLabel';
import { ProposerMark } from './ProposerMark';

export function ProposerLabel({ actor }: { actor: Proposal['proposer'] }) {
  if (actor.type === 'integration') return <IntegrationLabel actor={actor} />;
  if (actor.type !== 'agent') return <PersonName userId={actor.user_id} />;
  return (
    <span className="inline-flex min-w-0 flex-wrap items-center gap-1.5">
      <ProposerMark agent={actor.agent} />
      <span className="sr-only">AI-generated</span>
      <span className="relative z-10">
        <EntityChip refId={actor.agent.ref} />
      </span>
      <span>
        for <PersonName userId={actor.user_id} />
      </span>
    </span>
  );
}
