import { FieldDiff, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { PersonName, useEntity } from '@/shell/sdk';
import { proposalQuery } from '../api';
import type { Company, Deal, ProposalView } from '../types';
import { NamedChip } from './NamedChip';

/*
 * P5: the review-queue previews of the three CRM proposal kinds (C8, ADR-0090). The shell mounts
 * the renderer of a kind in place of its generic diff and hands it the proposal key, so the
 * renderer reads the proposal itself. The shell keeps the attribution, rationale, sources,
 * confidence, guard results and the decision buttons around it.
 */

type Diff = NonNullable<ProposalView['diff']>;
type Patch = Extract<Diff, { class: 'entity_patch' }>;
type Create = Extract<Diff, { class: 'entity_create' }>;

function Frame({ label, children }: { label: string; children: ReactNode }) {
  return (
    <section aria-label={label} className="space-y-3">
      {children}
    </section>
  );
}

/** Reads the proposal; `children` receives it once it is there. */
function WithProposal({
  id,
  label,
  children,
}: {
  id: string;
  label: string;
  children: (proposal: ProposalView) => ReactNode;
}) {
  const query = useQuery({ ...proposalQuery(id), refetchOnMount: 'always' });
  if (query.isError)
    return (
      <p role="alert" className="text-sm text-fg-2">
        Could not load the proposed change.
      </p>
    );
  const proposal = query.data;
  if (!proposal)
    return (
      <p role="status" className="text-sm text-fg-2">
        Loading the proposed change…
      </p>
    );
  if (proposal.redacted || !proposal.diff)
    return (
      <p className="rounded-md border border-line-2 bg-sunken p-3 text-sm">
        Some details are hidden because they include data you can&apos;t access
      </p>
    );
  return <Frame label={label}>{children(proposal)}</Frame>;
}

/** The company a proposal is about, by name; a deal key reads through to its company. */
function Subject({ target }: { target: string | null | undefined }) {
  const entity = useEntity(target ?? '');
  if (!target) return null;
  const data = entity.data as Company | Deal | undefined;
  const company = target.startsWith('D-')
    ? (data as Partial<Deal> | undefined)?.company?.key
    : target;
  return company ? <NamedChip refId={company} /> : null;
}

/** `crm.field`: the changed fields, old to new, each with its source and quoted evidence. */
export function CrmFieldProposal({ id }: { id: string }) {
  return (
    <WithProposal id={id} label="Profile change">
      {(proposal) => {
        const rows = (proposal.diff as Patch).rows;
        return (
          <>
            <div className="flex flex-wrap items-center gap-2 text-sm text-fg-2">
              <span>Changes to</span>
              <Subject target={proposal.target_ref} />
              <span>
                {rows.length} {rows.length === 1 ? 'field' : 'fields'}
              </span>
            </div>
            <FieldDiff rows={rows} caption="Proposed profile changes" />
          </>
        );
      }}
    </WithProposal>
  );
}

const outcomeWord = (status: unknown): string =>
  status === 'won' ? 'Won' : status === 'lost' ? 'Lost' : String(status);

/** `crm.deal_close`: the outcome the deal is closed with, and the lost reason. */
export function CrmDealCloseProposal({ id }: { id: string }) {
  return (
    <WithProposal id={id} label="Deal close">
      {(proposal) => {
        const rows = (proposal.diff as Patch).rows;
        const outcome = rows.find((r) => r.field === 'status')?.after;
        const reason = rows.find((r) => r.field === 'lost_reason')?.after;
        return (
          <>
            <div className="flex flex-wrap items-center gap-2 text-md">
              <span>Close</span>
              <Subject target={proposal.target_ref} />
              <span>as</span>
              <Pill>{outcomeWord(outcome)}</Pill>
            </div>
            {typeof reason === 'string' && reason !== '' && (
              <p className="text-sm text-fg-2">
                Reason: <span className="text-fg">{reason}</span>
              </p>
            )}
          </>
        );
      }}
    </WithProposal>
  );
}

/** "custom dev count" as the backend labels it, shown as "Dev count". */
const choiceLabel = (label: string): string => {
  const bare = label.replace(/^custom /, '');
  return bare.charAt(0).toUpperCase() + bare.slice(1);
};

/**
 * `crm.merge`: "Merge {from} into {into}" with the field choices. The diff names the survivor in
 * its `merged into` row and, per chosen field, the record whose value is kept (the row's `after`).
 * The agent's reason is the shell's rationale. One `deal in {pipeline}` row per conflicting
 * pipeline names the deal that survives (`after`) and the one merged away (`before`), each with
 * its stage; it reads "Open deal", as in the merge dialog, without the pipeline's slug.
 */
type DealSide = { ref: string; stage: string };

const dealSide = (value: unknown): DealSide | null => {
  if (typeof value !== 'object' || value === null) return null;
  const { ref, stage } = value as Record<string, unknown>;
  return typeof ref === 'string' && typeof stage === 'string' ? { ref, stage } : null;
};

export function CrmMergeProposal({ id }: { id: string }) {
  return (
    <WithProposal id={id} label="Merge">
      {(proposal) => {
        const rows = (proposal.diff as Patch).rows;
        const into = rows.find((r) => r.field === 'merged into')?.after;
        const loser = proposal.target_ref ?? '';
        const dealRows = rows.filter((r) => r.field.startsWith('deal in '));
        const choices = rows.filter(
          (r) =>
            r.field !== 'status' && r.field !== 'merged into' && !r.field.startsWith('deal in '),
        );
        return (
          <>
            <div className="flex flex-wrap items-center gap-2 text-md">
              <span>Merge</span>
              {loser ? <NamedChip refId={loser} /> : null}
              <span>into</span>
              {typeof into === 'string' ? <NamedChip refId={into} /> : null}
            </div>
            {choices.length > 0 ? (
              <ul
                aria-label="Field choices"
                className="divide-y divide-line rounded-md border border-line bg-surface"
              >
                {choices.map((row) => (
                  <li
                    key={row.field}
                    className="flex flex-wrap items-center gap-2 px-3 py-2 text-md"
                  >
                    <span className="font-medium text-fg-2">{choiceLabel(row.label)}</span>
                    <span className="text-fg-3">from</span>
                    {typeof row.after === 'string' ? <NamedChip refId={row.after} /> : null}
                  </li>
                ))}
              </ul>
            ) : (
              <p className="text-sm text-fg-2">Every field keeps the survivor&apos;s value.</p>
            )}
            {dealRows.length > 0 ? (
              <ul
                aria-label="Deal choices"
                className="divide-y divide-line rounded-md border border-line bg-surface"
              >
                {dealRows.map((row) => {
                  const kept = dealSide(row.after);
                  const merged = dealSide(row.before);
                  if (!kept || !merged) return null;
                  return (
                    <li
                      key={row.field}
                      className="flex flex-wrap items-center gap-2 px-3 py-2 text-md"
                    >
                      <span className="font-medium text-fg-2">Open deal</span>
                      <span className="text-fg-3">keeps</span>
                      <NamedChip refId={kept.ref} />
                      <span className="text-fg-2">({kept.stage})</span>
                      <span className="text-fg-3">·</span>
                      <span className="text-fg-3">merges away</span>
                      <NamedChip refId={merged.ref} />
                      <span className="text-fg-2">({merged.stage})</span>
                    </li>
                  );
                })}
              </ul>
            ) : null}
          </>
        );
      }}
    </WithProposal>
  );
}

const ENTITY_WORDS: Record<string, string> = { company: 'company', contact: 'contact' };

/** `crm.create`: the company or the contact the change would create, field by field. */
export function CrmCreateProposal({ id }: { id: string }) {
  return (
    <WithProposal id={id} label="New record">
      {(proposal) => {
        const diff = proposal.diff as Create;
        const kind = ENTITY_WORDS[diff.entity_kind] ?? diff.entity_kind;
        return (
          <>
            <p className="text-md font-medium">New {kind}</p>
            <ul
              aria-label={`New ${kind} fields`}
              className="divide-y divide-line rounded-md border border-line bg-surface"
            >
              {diff.fields.map((field) => (
                <li
                  key={field.label}
                  className="grid grid-cols-[minmax(80px,1fr)_2fr] gap-3 px-3 py-2 text-md"
                >
                  <span className="font-medium text-fg-2">{field.label}</span>
                  <span className="break-words whitespace-pre-wrap">{fieldValue(field)}</span>
                </li>
              ))}
            </ul>
          </>
        );
      }}
    </WithProposal>
  );
}

function fieldValue(field: Create['fields'][number]): ReactNode {
  const { value, value_type: type } = field;
  if (type === 'refs' && typeof value === 'string') return <NamedChip refId={value} />;
  if (type === 'people' && typeof value === 'string') return <PersonName userId={value} />;
  if (type === 'list' && Array.isArray(value)) return value.map(String).join(', ');
  if (value === null || value === undefined || value === '') return '—';
  if (typeof value === 'boolean') return value ? 'Yes' : 'No';
  return typeof value === 'string' ? value : JSON.stringify(value);
}
