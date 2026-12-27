import { useQuery } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';
import type { Paths } from '@wrapt/api-client/client';

/*
 * The review-queue preview of `web.event_definition` (C8, ADR-0090, PRD-07 PA-FR-12, `web.define_event`): an
 * agent's proposal for a new event, shown as the fields of the definition it would create. The
 * shell mounts the renderer in place of its generic diff and hands it the proposal key; it keeps
 * the attribution, rationale, confidence and the decision buttons around it.
 */

type ProposalView =
  Paths['/api/v1/review/proposals/{key}']['get']['responses'][200]['content']['application/json'];
type Diff = NonNullable<ProposalView['diff']>;
type Create = Extract<Diff, { class: 'entity_create' }>;

const proposalQuery = (key: string) =>
  auxQueryOptions<ProposalView>({
    module: 'web',
    name: 'proposal',
    params: key,
    fetch: (signal) =>
      moduleRequest<ProposalView>('GET', '/api/v1/review/proposals/{key}', {
        pathParams: { key },
        signal,
      }),
  });

function fieldValue(field: Create['fields'][number]): ReactNode {
  const { value, value_type: type } = field;
  if (type === 'list' && Array.isArray(value))
    return (
      <ul className="m-0 flex list-none flex-col gap-0.5 p-0 font-mono text-[12px]">
        {value.map((v) => (
          <li key={String(v)}>{String(v)}</li>
        ))}
      </ul>
    );
  if (value === null || value === undefined || value === '') return '—';
  return typeof value === 'string' ? value : JSON.stringify(value);
}

/** `web.event_definition`: the event and its declared properties. */
export function WebEventDefinitionProposal({ id }: { id: string }) {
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
  if (proposal.redacted || !proposal.diff || proposal.diff.class !== 'entity_create')
    return (
      <p className="rounded-md border border-line-2 bg-sunken p-3 text-sm">
        Some details are hidden because they include data you can&apos;t access
      </p>
    );
  const diff = proposal.diff;
  return (
    <section aria-label="New event definition" className="space-y-3">
      <p className="text-md font-medium">New {diff.entity_kind}</p>
      <ul
        aria-label="New event definition fields"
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
    </section>
  );
}
