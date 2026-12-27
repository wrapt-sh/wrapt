import { AgentMark, type Agent } from '@wrapt/ui';
import { EntityLink, PersonName } from '@/shell/sdk';

/**
 * The part of an actor the line shows. A recorded edit (`AgentEditRecord`) carries only the
 * source run and `on_behalf_of`, so it has no `agent`: the mark then comes from the source's key
 * (`L-` is a loop). A proposal's proposer is a full actor with its provider.
 */
export interface EditActor {
  user_id?: string | null;
  agent?: { provider: string; kind: string } | null;
}

/** The mark and name of an agent from the actor's provider; an unknown provider gets the fallback mark (D4). */
export function agentOf(
  actor: EditActor | null | undefined,
  sourceRef: string,
): { agent: Agent; label: string } {
  const provider = actor?.agent?.provider;
  if (provider === 'claude_code') return { agent: 'claude', label: 'Claude Code' };
  if (provider === 'codex') return { agent: 'codex', label: 'Codex' };
  if (actor?.agent?.kind === 'loop_run' || sourceRef.startsWith('L-'))
    return { agent: 'loop', label: 'Loop' };
  return { agent: 'agent', label: 'Agent' };
}

/** "3 blocks", "1 block". */
export function blocks(n: number): string {
  return `${String(n)} block${n === 1 ? '' : 's'}`;
}

/**
 * "Claude Code in TH-1 for Maya edited 3 blocks": the agent's mark, its label, the source run as a
 * link, the person it acts for (their directory name) and what it did.
 */
export function Attribution({
  actor,
  sourceRef,
  did,
}: {
  actor: EditActor | null | undefined;
  sourceRef: string;
  did: string;
}) {
  const { agent, label } = agentOf(actor, sourceRef);
  const onBehalf = actor?.user_id;
  return (
    <p className="flex items-start gap-2 text-md">
      <AgentMark agent={agent} label={label} size="sm" />
      <span className="min-w-0">
        {label} in <EntityLink refId={sourceRef}>{sourceRef}</EntityLink>
        {onBehalf === undefined ? null : (
          <>
            {' for '}
            <PersonName userId={onBehalf} />
          </>
        )}{' '}
        {did}
      </span>
    </p>
  );
}
