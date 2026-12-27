import { formatNumber } from '@wrapt/charts';
import { toApiError } from '@wrapt/api-client/query';
import { Button, Drawer, DrawerBody, DrawerContent, DrawerHeader, DrawerTitle } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useState } from 'react';
import { PersonName, Panel, TD, TH, useCurrentUser } from '@/shell/sdk';
import {
  adHocQuery,
  deprecateEventDefinition,
  eventDefinitionQuery,
  updateEventDefinition,
} from '../api';
import type { EventDefinition } from '../types';
import { EventStatusTag, when } from './EventParts';
import { RefChip } from './RefChip';

/**
 * The definition drawer of an event (`?event=<namespace>/<name>`): status, owner, source, the
 * declared properties, the metrics that read it and, from the last seven days of stored events,
 * how many matched the definition (planned), were not in it (unplanned) or broke it (violation).
 * *Approve* turns a draft into an active event and *Deprecate* retires it (the registry's REST
 * API; the server decides who may).
 */
export function EventDrawer({
  namespace,
  name,
  onClose,
}: {
  namespace: string;
  name: string;
  onClose: () => void;
}) {
  const query = useQuery(eventDefinitionQuery(namespace, name));
  return (
    <Drawer
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DrawerContent aria-label={name}>
        <DrawerHeader>
          <DrawerTitle className="font-mono">{name}</DrawerTitle>
        </DrawerHeader>
        <DrawerBody>
          {query.isError ? (
            toApiError(query.error).kind === 'not_found' ? (
              <p className="text-fg-3">This event is not in the registry yet.</p>
            ) : (
              <div role="alert" className="flex items-center gap-3 text-bad-ink">
                <span>The event could not be loaded.</span>
                <Button
                  size="sm"
                  onClick={() => {
                    void query.refetch();
                  }}
                >
                  Retry
                </Button>
              </div>
            )
          ) : query.data === undefined ? (
            <p role="status" className="text-fg-3">
              Loading
            </p>
          ) : (
            <Detail def={query.data} />
          )}
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}

const SERVER_NO = {
  approve: 'You cannot approve this event.',
  deprecate: 'Only the owner or an administrator can deprecate this event.',
} as const;

function Detail({ def }: { def: EventDefinition }) {
  const me = useCurrentUser();
  const [confirming, setConfirming] = useState(false);
  const [problem, setProblem] = useState<string>();
  const change = useMutation({
    mutationFn: (action: 'approve' | 'deprecate') =>
      action === 'approve'
        ? updateEventDefinition(def, { status: 'active' })
        : deprecateEventDefinition(def),
    onSuccess: () => {
      setProblem(undefined);
      setConfirming(false);
    },
    onError: (error, action) => {
      setConfirming(false);
      const api = toApiError(error);
      setProblem(
        api.kind === 'forbidden'
          ? SERVER_NO[action]
          : api.kind === 'version_conflict'
            ? 'This event changed. Close the drawer and open it again.'
            : api.message || 'The change did not go through. Try again.',
      );
    },
  });
  const canAct = me.role !== 'guest';
  const canApprove = canAct && def.status === 'draft';
  const canDeprecate = canAct && (def.status === 'active' || def.status === 'draft');
  return (
    <>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        <EventStatusTag status={def.status} />
        <span className="text-fg-2">{def.namespace}</span>
        <span className="text-fg-2">Source: {def.source}</span>
        {def.task ? <RefChip refId={def.task} /> : null}
        <span className="flex-1" />
        {canApprove ? (
          <Button
            size="sm"
            variant="primary"
            disabled={change.isPending}
            onClick={() => {
              setProblem(undefined);
              change.mutate('approve');
            }}
          >
            Approve
          </Button>
        ) : null}
        {canDeprecate && !confirming ? (
          <Button
            size="sm"
            disabled={change.isPending}
            onClick={() => {
              setConfirming(true);
            }}
          >
            Deprecate
          </Button>
        ) : null}
      </div>
      {confirming ? (
        <div
          role="group"
          aria-label="Confirm deprecation"
          className="flex flex-wrap items-center gap-2 rounded-sm bg-sunken px-2.5 py-1.5 text-sm"
        >
          <span>Deprecate this event? New metrics will not be able to use it.</span>
          <Button
            size="sm"
            onClick={() => {
              setConfirming(false);
            }}
          >
            Cancel
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={change.isPending}
            onClick={() => {
              change.mutate('deprecate');
            }}
          >
            Confirm deprecate
          </Button>
        </div>
      ) : null}
      {problem ? (
        <p role="alert" className="rounded-sm bg-sunken px-2.5 py-1.5 text-sm text-bad-ink">
          {problem}
        </p>
      ) : null}
      {def.description ? <p className="text-md">{def.description}</p> : null}
      <p className="text-[12.5px] text-fg-2">
        {def.owner_id ? (
          <>
            Owner <PersonName userId={def.owner_id} />
            {' · '}
          </>
        ) : null}
        Plan version {def.plan_version} · updated {when(def.updated_at)}
        {def.deprecated_at ? ` · deprecated ${when(def.deprecated_at)}` : ''}
      </p>
      <Properties def={def} />
      <Dependents def={def} />
      <SchemaCheck def={def} />
    </>
  );
}

function Properties({ def }: { def: EventDefinition }) {
  return (
    <Panel title="Properties">
      {def.properties.length === 0 ? (
        <p className="text-fg-3">No properties declared.</p>
      ) : (
        <table className="w-full border-collapse text-[12.5px]">
          <thead>
            <tr>
              <th className={TH}>Property</th>
              <th className={TH}>Type</th>
              <th className={TH}>Required</th>
              <th className={TH}>Personal data</th>
            </tr>
          </thead>
          <tbody>
            {def.properties.map((p) => (
              <tr key={p.name} className="group/row">
                <td className={`${TD} font-mono text-[12px]`}>{p.name}</td>
                <td className={`${TD} text-fg-2`}>{p.value_type}</td>
                <td className={`${TD} text-fg-2`}>{p.required ? 'Yes' : 'No'}</td>
                <td className={`${TD} text-fg-2`}>
                  {p.pii_class && p.pii_class !== 'none'
                    ? `${p.pii_class}${p.pii_rule ? `, ${p.pii_rule}` : ''}`
                    : '–'}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Panel>
  );
}

function Dependents({ def }: { def: EventDefinition }) {
  const metrics = def.dependent_metrics ?? [];
  return (
    <Panel title="Used by metrics">
      {metrics.length === 0 ? (
        <p className="text-fg-3">No metric reads this event.</p>
      ) : (
        <ul className="m-0 flex list-none flex-col gap-1 p-0 text-[12.5px]">
          {metrics.map((m) => (
            <li key={m.key}>
              <Link
                to="/product/metrics/$key"
                params={{ key: m.key }}
                className="text-accent-ink hover:underline"
              >
                {m.name}
              </Link>
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

const CHECKS = [
  ['planned', 'Planned'],
  ['unplanned', 'Unplanned'],
  ['violation', 'Violations'],
] as const;

/** The stored events of the last seven days by `schema_status` (a C3 breakdown of the event). */
function SchemaCheck({ def }: { def: EventDefinition }) {
  const result = useQuery(
    adHocQuery({
      kind: 'breakdown',
      namespace: def.namespace,
      range: { last: '7d' },
      fields: ['schema_status'],
      measure: { id: 'A', event: def.name, measure: { type: 'count' } },
    }),
  );
  const rows = result.data?.kind === 'breakdown' ? result.data.rows : [];
  const count = (status: string): number =>
    rows.find((r) => r.values['schema_status'] === status)?.value ?? 0;
  return (
    <Panel title="Schema check" note="Last 7 days">
      {result.isError ? (
        <p role="alert" className="text-bad-ink">
          The schema check could not be loaded.
        </p>
      ) : result.isPending ? (
        <p role="status" className="text-fg-3">
          Loading
        </p>
      ) : (
        <dl className="m-0 grid grid-cols-3 gap-2">
          {CHECKS.map(([status, label]) => (
            <div key={status} className="flex flex-col gap-0.5">
              <dt className="text-[12px] text-fg-3">{label}</dt>
              <dd className="m-0 text-[15px] font-semibold tabular-nums">
                {formatNumber(count(status))}
              </dd>
            </div>
          ))}
        </dl>
      )}
    </Panel>
  );
}
