import { Pill } from '@wrapt/ui';
import { ProposalMarkdown } from './ProposalMarkdown';
import type { ReactNode } from 'react';
import { EntityChip } from '@/shell/entity/EntityChip';
import { PersonName, usePersonName } from '@/shell/people/PersonName';
import type { DiffDoc, Proposal } from './api';
import { ProposerMark } from './ProposerMark';

type OutboundDiff = Extract<DiffDoc, { class: 'outbound_action' }>;

/** A recipient as `Name <address>` or a bare address. */
export function parseRecipient(value: string): { name: string | null; email: string } {
  const match = /^\s*(.*?)\s*<([^>]+)>\s*$/.exec(value);
  const name = match?.[1];
  return { name: name ? name : null, email: (match?.[2] ?? value).trim() };
}

const firstName = (name: string) => name.trim().split(/\s+/)[0] ?? name;

function Status({ proposal: p }: { proposal: Proposal }) {
  if (p.state === 'applied' || p.state === 'auto_applied')
    return <Pill variant="ship">Sent from your Gmail</Pill>;
  if (p.state === 'pending') return <Pill variant="accent">Needs review</Pill>;
  if (p.state === 'approved' || p.op != null) return <Pill>Sending…</Pill>;
  if (p.state === 'failed') return <Pill>Not sent</Pill>;
  if (p.state === 'rejected') return <Pill variant="done">Rejected</Pill>;
  return <Pill>{p.state}</Pill>;
}

/** The person an email draft was made for: the only one who may edit it (ADR-0110 section 11 M3). */
export function onBehalfOf(p: Proposal): string {
  const actor = p.proposer;
  return actor.type === 'agent' || actor.type === 'user' ? actor.user_id : p.created_by;
}

function DraftedBy({ proposal: p }: { proposal: Proposal }) {
  const actor = p.proposer;
  const onBehalf = onBehalfOf(p);
  const loop = actor.type === 'agent' && actor.agent.kind === 'loop_run';
  return (
    <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
      {actor.type === 'agent' && (
        <>
          <ProposerMark agent={actor.agent} />
          <span className="grow">
            Drafted by {loop ? 'Loop' : 'agent'} on behalf of{' '}
            <PersonName userId={onBehalf} className="font-medium" />
          </span>
          <span className="relative z-10">
            <EntityChip refId={actor.agent.ref} />
          </span>
        </>
      )}
      {actor.type !== 'agent' && (
        <span className="grow">
          Drafted by <PersonName userId={onBehalf} className="font-medium" />
        </span>
      )}
    </div>
  );
}

function Note({ proposal: p }: { proposal: Proposal }) {
  const actor = p.proposer;
  const who = usePersonName(actor.type === 'agent' ? actor.user_id : p.created_by).name;
  return (
    <span className="text-xs text-fg-3">
      The email goes from your Gmail, not from {firstName(who)}&apos;s. No tracking.
    </span>
  );
}

/**
 * The review card of an `outreach.send` proposal (mockup `mlReviewPage`, ADR-0110): who drafted it,
 * From (the approver's own Gmail), To, Cc, Subject and the text as Markdown, then the decision
 * actions (`children`). The text is Markdown with raw HTML shown as text.
 */
export function OutreachCard({
  proposal: p,
  diff,
  children,
}: {
  proposal: Proposal;
  diff: OutboundDiff;
  children?: ReactNode;
}) {
  const to = (diff.recipients ?? []).map(parseRecipient);
  const cc = diff.cc ?? [];
  const title = `Send email to ${to[0]?.name ?? to[0]?.email ?? 'recipient'}`;
  return (
    <section
      aria-label={title}
      className="overflow-hidden rounded-md border border-line bg-surface"
    >
      <div className="flex flex-wrap items-center gap-2 border-b border-line px-4 py-2.5">
        <span className="font-mono text-xs text-fg-3">{p.key}</span>
        <h3 className="text-md font-medium">{title}</h3>
        <span className="rounded-sm bg-sunken px-1.5 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
          outbound_action
        </span>
        <span className="grow" />
        <Status proposal={p} />
      </div>
      <div className="flex flex-col gap-3 p-4">
        <DraftedBy proposal={p} />
        <dl className="grid grid-cols-[72px_minmax(0,1fr)] gap-x-3 gap-y-1.5 text-md">
          <dt className="text-fg-3">From</dt>
          <dd>
            {diff.sender ? (
              <>
                <span className="font-mono">{diff.sender.address}</span>{' '}
                <span className="text-fg-3">· you, the person who approves</span>
              </>
            ) : (
              <span className="text-fg-3">
                Not available: email is not enabled on your Google connection
              </span>
            )}
          </dd>
          <dt className="text-fg-3">To</dt>
          <dd className="break-words">
            {to.map((r, i) => (
              <span key={i}>
                {i > 0 && ', '}
                {r.name ? `${r.name} ` : ''}
                <span className={r.name ? 'font-mono text-fg-3' : 'font-mono'}>{r.email}</span>
              </span>
            ))}
          </dd>
          {cc.length > 0 && (
            <>
              <dt className="text-fg-3">Cc</dt>
              <dd className="break-words">{cc.join(', ')}</dd>
            </>
          )}
          <dt className="text-fg-3">Subject</dt>
          <dd className="break-words">{diff.subject ?? ''}</dd>
        </dl>
        <div
          data-slot="mail-quote"
          className="rounded-sm border border-line bg-sunken px-3 py-2.5 text-md"
        >
          <ProposalMarkdown markdown={diff.text} />
        </div>
        {children}
        <div className="flex justify-end">
          <Note proposal={p} />
        </div>
      </div>
    </section>
  );
}
