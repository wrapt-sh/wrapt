import type { WraptYProvider } from '@wrapt/editor/provider';
import type { CollabSession } from '@wrapt/editor';
import { AgentMark, type Agent } from '@wrapt/ui';
import { useEffect, useState } from 'react';
import { EntityLink } from '@/shell/sdk';

interface Participant {
  id: string;
  name: string;
  agentRef: string | null;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null;

/** People first, then agents; one entry per user, whatever the number of tabs. */
function participants(provider: WraptYProvider): Participant[] {
  const seen = new Map<string, Participant>();
  for (const state of provider.awarenessStates().values()) {
    const user = state.user;
    if (!isRecord(user) || typeof user.id !== 'string' || typeof user.name !== 'string') continue;
    const agent = user.agent;
    const agentRef = isRecord(agent) && typeof agent.ref === 'string' ? agent.ref : null;
    seen.set(user.id, { id: user.id, name: user.name, agentRef });
  }
  const all = [...seen.values()];
  return [...all.filter((p) => p.agentRef === null), ...all.filter((p) => p.agentRef !== null)];
}

/**
 * The mark of an agent on the page, from its awareness name ("<provider> <ref>", for example
 * "claude_code TH-4"): a vendor's logo only when the name says it is that vendor's agent
 * (threads-composer D4), the loop drawing for a loop run, and the fallback mark named "Agent"
 * otherwise, as the edit attribution does (`agentOf`).
 */
function markFor(p: Participant): { agent: Agent; label: string } {
  const lower = p.name.toLowerCase();
  if (lower.includes('claude')) return { agent: 'claude', label: 'Claude Code' };
  if (lower.includes('codex')) return { agent: 'codex', label: 'Codex' };
  if (p.agentRef?.startsWith('L-') || lower.includes('loop'))
    return { agent: 'loop', label: 'Loop' };
  return { agent: 'agent', label: 'Agent' };
}

/**
 * "Editing now" (NTS-FR-31): who else is on the page, from the provider's awareness states (they
 * are read again on every awareness change). Agents show their mark and a link to their ref.
 */
export function EditingNow({
  provider,
  awareness,
}: {
  provider: WraptYProvider;
  awareness: CollabSession['awareness'];
}) {
  const [, setVersion] = useState(0);
  useEffect(() => {
    const changed = (): void => {
      setVersion((v) => v + 1);
    };
    awareness.on('change', changed);
    awareness.on('update', changed);
    return () => {
      awareness.off('change', changed);
      awareness.off('update', changed);
    };
  }, [awareness]);
  const others = participants(provider);
  if (others.length === 0) return null;
  return (
    <div
      role="group"
      aria-label="Editing now"
      className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-3"
    >
      {others.map((p) => (
        <span key={p.id} className="inline-flex items-center gap-1.5">
          {p.agentRef === null ? (
            <span>{p.name}</span>
          ) : (
            <>
              <AgentMark {...markFor(p)} size="sm" />
              <span>{p.name}</span>
              <EntityLink refId={p.agentRef} className="underline underline-offset-2">
                {p.agentRef}
              </EntityLink>
            </>
          )}
        </span>
      ))}
    </div>
  );
}
