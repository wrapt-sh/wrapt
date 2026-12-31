import { Button, FieldDiff, ProseDiff } from '@wrapt/ui';
import { useState, type ReactNode } from 'react';
import { ProposalMarkdown } from './ProposalMarkdown';
import { EntityChip } from '@/shell/entity/EntityChip';
import { PersonName } from '@/shell/people/PersonName';
import type { DiffDoc, Proposal } from './api';
import { ProposalTime } from './Attribution';
import { isOutreach } from './model';
import { OutreachCard } from './OutreachCard';
import { PlanSections } from './PlanSections';

/** Module-owned JSON is always text unless its type explicitly names a person or ref. */
export function valueText(value: unknown): string {
  if (value == null) return '—';
  if (typeof value === 'string') return value;
  return JSON.stringify(value);
}

export function OutboundPreview({
  diff,
}: {
  diff: Extract<DiffDoc, { class: 'outbound_action' }>;
}) {
  const count = Array.from(diff.text).length;
  const over = diff.limit != null && count > diff.limit;
  return (
    <section
      aria-label="Outbound preview"
      className="space-y-3 rounded-md border border-line bg-surface p-4"
    >
      <h3 className="text-sm font-medium">{diff.channel}</h3>
      <p className="text-md whitespace-pre-wrap break-words">{diff.text}</p>
      <p className={over ? 'text-sm text-bad-ink' : 'text-sm text-fg-2'}>
        {count}
        {diff.limit != null ? ` of ${String(diff.limit)}` : ''} characters
        {over ? ' · Over the limit' : ''}
      </p>
      <p className="text-sm text-fg-2">
        Send time: {diff.send_at ? <ProposalTime at={diff.send_at} /> : 'Not scheduled'}
      </p>
      <p className="text-sm text-fg-2">
        Recipients: {diff.recipients?.join(', ') || 'None specified'}
      </p>
    </section>
  );
}

export function DiffView({
  diff,
  proposal,
  children,
}: {
  diff: DiffDoc | null | undefined;
  /** The proposal the diff belongs to: an `outreach.send` one gets the review card (ADR-0110). */
  proposal?: Proposal;
  /** The decision actions, shown inside the review card. */
  children?: ReactNode;
}) {
  const [original, setOriginal] = useState(false);
  switch (diff?.class) {
    case 'entity_patch':
      return (
        <FieldDiff
          rows={diff.rows}
          renderRef={(ref) => <EntityChip refId={ref} />}
          renderPerson={(id) => <PersonName userId={id} />}
        />
      );
    case 'entity_create': {
      const sectioned = diff.fields.filter((f) => f.value_type === 'sections');
      const plain = diff.fields.filter((f) => f.value_type !== 'sections');
      return (
        <div className="space-y-4">
          {plain.length > 0 && (
            <ul
              aria-label="New entity fields"
              className="divide-y divide-line rounded-md border border-line bg-surface"
            >
              {plain.map((field, index) => (
                <li
                  key={index}
                  className="grid grid-cols-[minmax(80px,1fr)_2fr] gap-3 px-3 py-2 text-md"
                >
                  <span className="font-medium text-fg-2">{field.label}</span>
                  <span className="whitespace-pre-wrap break-words">
                    {(field.value_type === 'refs' || field.value_type === 'people') &&
                    Array.isArray(field.value) &&
                    field.value.every((v: unknown) => typeof v === 'string')
                      ? field.value.map((v: string, i: number) => (
                          <span key={i} className="mr-2">
                            {field.value_type === 'refs' ? (
                              <EntityChip refId={v} />
                            ) : (
                              <PersonName userId={v} />
                            )}
                          </span>
                        ))
                      : valueText(field.value)}
                  </span>
                </li>
              ))}
            </ul>
          )}
          {sectioned.length > 0 && <PlanSections fields={sectioned} />}
        </div>
      );
    }
    case 'long_text':
      return (
        <div className="space-y-3">
          <ProseDiff
            before={diff.before_md}
            after={diff.after_md}
            renderPreview={(markdown) => <ProposalMarkdown markdown={markdown} />}
          />
          {diff.proposed_md != null && (
            <>
              <Button
                size="sm"
                variant="ghost"
                aria-pressed={original}
                onClick={() => {
                  setOriginal((shown) => !shown);
                }}
              >
                {original ? 'Hide the original proposal' : 'Show the original proposal'}
              </Button>
              {original && (
                <ProseDiff
                  label="Original proposal"
                  before={diff.before_md}
                  after={diff.proposed_md}
                  renderPreview={(markdown) => <ProposalMarkdown markdown={markdown} />}
                />
              )}
            </>
          )}
        </div>
      );
    case 'outbound_action':
      return !__WRAPT_CORE__ && proposal && isOutreach(proposal) ? (
        <OutreachCard proposal={proposal} diff={diff}>
          {children}
        </OutreachCard>
      ) : (
        <OutboundPreview diff={diff} />
      );
    default:
      return <p className="text-md text-fg-2">No preview available</p>;
  }
}
