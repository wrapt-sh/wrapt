import { AgentMark, type Agent } from '@wrapt/ui';
import type { Proposal } from './api';

type AgentInfo = Extract<Proposal['proposer'], { type: 'agent' }>['agent'];

/**
 * The agent id and label of a proposal's agent: the loop drawing for a loop run, and a vendor's
 * logo only when the provider names that vendor's agent (threads-composer D4: a logo names only
 * its agent). The labels are the agents' own ("Claude Code", as in the Threads options). A provider
 * we do not know (agent tokens carry `unknown` today) gets the fallback mark named "Agent".
 */
export function agentMarkOf(agent: AgentInfo): { agent: Agent; label: string } {
  if (agent.kind === 'loop_run') return { agent: 'loop', label: 'Loop' };
  const provider = agent.provider.toLowerCase();
  if (provider.includes('claude')) return { agent: 'claude', label: 'Claude Code' };
  if (provider.includes('codex')) return { agent: 'codex', label: 'Codex' };
  return { agent: 'agent', label: 'Agent' };
}

/** The mark of a proposal's agent. */
export function ProposerMark({ agent }: { agent: AgentInfo }) {
  return <AgentMark {...agentMarkOf(agent)} size="sm" />;
}
