import { Icon } from '@wrapt/ui';
import { ChartColumn, CircleDollarSign, FlaskConical, Terminal, Users } from 'lucide-react';
import type { ReactNode } from 'react';
import { EntityChip } from '@/shell/sdk';
import type { EventsTabGoal } from '../types';
import { Panel } from './parts';

/** One mockup `.row`: an icon and the sentence. */
function Row({ icon, children }: { icon: typeof Users; children: ReactNode }) {
  return (
    <div className="flex min-w-0 items-center gap-2.5 border-t border-line py-2 first:border-t-0">
      <Icon icon={icon} size={16} className="shrink-0 text-fg-3" />
      <div className="min-w-0 flex-1">{children}</div>
    </div>
  );
}

/**
 * "Where this data goes" (mockup `vWeb`, events tab; DT5b B3). One row for each usage the server
 * returned of a goal's metric (names through the entity chip, never raw ids), then a row per
 * module that exists: agents always (the `web` toolset ships with this module), the product,
 * Revenue and CRM hand-offs only when those modules are enabled (DT5c: company visits show as
 * signals on CRM cards).
 */
export function WhereDataGoes({
  goals,
  modules,
  showAgents = true,
}: {
  goals: readonly EventsTabGoal[];
  modules: { product: boolean; revenue: boolean; crm: boolean };
  showAgents?: boolean;
}) {
  const usages = goals.flatMap((g) =>
    g.metrics.flatMap((m) => m.usages.map((u) => ({ goal: g, metric: m, usage: u }))),
  );
  const rows =
    usages.length +
    (showAgents ? 1 : 0) +
    (modules.product ? 1 : 0) +
    (modules.revenue ? 1 : 0) +
    (modules.crm ? 1 : 0);
  return (
    <Panel title="Where this data goes">
      {rows === 0 ? (
        <p className="py-2 text-fg-3">Nothing uses these events yet.</p>
      ) : (
        <div className="flex flex-col">
          {usages.map(({ goal, metric, usage }) => (
            <Row key={`${metric.key}-${usage.key}`} icon={FlaskConical}>
              {usage.entity_type === 'experiment' ? (
                <>
                  Experiment metrics: {goal.name} feeds{' '}
                  <EntityChip refId={usage.key} title={usage.title} />
                </>
              ) : (
                <>
                  &quot;{metric.title}&quot; is used by{' '}
                  <EntityChip refId={usage.key} title={usage.title} />
                </>
              )}
            </Row>
          ))}
          {showAgents ? (
            <Row icon={Terminal}>
              Agent threads query it with <span className="font-mono">web.query()</span>
            </Row>
          ) : null}
          {modules.product ? (
            <Row icon={ChartColumn}>
              Signups hand off to product analytics with the same visitor ID
            </Row>
          ) : null}
          {modules.revenue ? (
            <Row icon={CircleDollarSign}>
              Paid signups are matched to Stripe customers in Revenue
            </Row>
          ) : null}
          {modules.crm ? <Row icon={Users}>Company visits show as signals on CRM cards</Row> : null}
        </div>
      )}
    </Panel>
  );
}
