import { Pill } from '@wrapt/ui';
import { useState } from 'react';
import { useResolvedRef } from '@/shell/peek/use-resolved-ref';
import { EntityChip, parseRef, PersonName } from '@/shell/sdk';
import type { AuditEntry } from './api';

export const categoryLabels: Record<string, string> = {
  security: 'Security',
  domain_write: 'Domain writes',
  sensitive_read: 'Sensitive reads',
  agent_call: 'Agent calls',
};
const outcomeLabels: Record<string, string> = {
  success: 'Success',
  denied: 'Denied',
  failed: 'Failed',
};

export function Outcome({ value }: { value: string }) {
  return (
    <Pill variant={value === 'success' ? 'ship' : value === 'failed' ? 'rec' : 'neutral'}>
      {outcomeLabels[value] ?? value}
    </Pill>
  );
}

function NamedEntity({ refId }: { refId: string }) {
  const [target, setTarget] = useState(refId);
  const state = useResolvedRef(target, setTarget);
  if (state.status === 'error') return <span className="text-fg-2">Name unavailable</span>;
  if (state.status === 'loading') return <span className="text-fg-2">Loading entity…</span>;
  const resolved = state.resolved;
  return (
    <EntityChip
      refId={resolved.canonical_ref}
      title={resolved.title ?? undefined}
      state={resolved.state === 'merged' ? 'unavailable' : resolved.state}
    />
  );
}

/** People and entities always go through their visibility-aware name resolvers (D6, D13). */
export function AuditSubject({ value }: { value: string | null }) {
  if (!value) return <span className="text-fg-3">—</span>;
  if (value.startsWith('user:')) return <PersonName userId={value.slice(5)} />;
  if (!parseRef(value).ok) return <span className="text-fg-2">Unknown entity</span>;
  return <NamedEntity key={value} refId={value} />;
}

export function actorFields(actor: unknown): Record<string, unknown> {
  return typeof actor === 'object' && actor !== null && !Array.isArray(actor)
    ? (actor as Record<string, unknown>)
    : {};
}

export function AuditActor({
  entry,
}: {
  entry: Pick<AuditEntry, 'actor' | 'actor_user_id' | 'agent_ref'>;
}) {
  const actor = actorFields(entry.actor);
  const kind = typeof actor['type'] === 'string' ? actor['type'] : undefined;
  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      {kind === 'integration' ? (
        <span>
          {typeof actor['integration'] === 'string' ? actor['integration'] : 'Integration'}
        </span>
      ) : kind === 'system' ? (
        <span>{typeof actor['component'] === 'string' ? actor['component'] : 'Wrapt'}</span>
      ) : (
        <PersonName userId={entry.actor_user_id} actorKind={kind} />
      )}
      {entry.agent_ref && <AuditSubject value={entry.agent_ref} />}
    </span>
  );
}
