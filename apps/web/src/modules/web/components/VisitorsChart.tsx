import { ChartViewToggle, TimeSeriesChart, type ChartView } from '@wrapt/charts';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { EntityChip, usePeek } from '@/shell/sdk';
import { annotationsQuery } from '../api';
import { annotationBounds, chartAnnotations, datedAnnotations, legendText } from '../annotations';
import { Panel } from './parts';

/*
 * "Visitors per day" (mockup `lineChart`, DT5b B5) through the shared chart kit (ADR-0023): the
 * line with its area, the crosshair tooltip with the day's signups, the keyboard reading, the
 * figure summary and the Chart / Table views. The toggle sits in the panel header, where the
 * mockup keeps a panel's actions. The numbered markers are the property's product annotations
 * (DT6b W): a click opens the task, test or launch they point to, as in Product analytics.
 */

export interface ChartDay {
  iso: string;
  visitors: number;
  signups: number;
}

export function VisitorsChart({
  days,
  namespace,
  range,
}: {
  days: readonly ChartDay[];
  /** The property's identity namespace: the annotations' scope. */
  namespace?: string | undefined;
  range?: { from: string; to: string } | undefined;
}) {
  const [view, setView] = useState<ChartView>('chart');
  const peek = usePeek();
  const bounds = range ? annotationBounds(range) : undefined;
  const found = useQuery({
    ...annotationsQuery(namespace ?? '', bounds?.from ?? '', bounds?.to ?? ''),
    enabled: namespace !== undefined && bounds !== undefined,
  });
  const dated = datedAnnotations(
    found.data?.items ?? [],
    days.map((d) => d.iso),
  );
  const markers = chartAnnotations(dated);
  return (
    <Panel
      title="Visitors per day"
      {...(markers.length > 0
        ? { note: 'Numbered markers are launches and experiments. Click one to open it.' }
        : {})}
      actions={<ChartViewToggle view={view} onChange={setView} />}
    >
      <TimeSeriesChart
        title="Visitors per day"
        hideTitle
        view={view}
        onViewChange={setView}
        series={[
          {
            id: 'visitors',
            label: 'Visitors',
            slot: 1,
            data: days.map((d) => ({ x: d.iso, y: d.visitors })),
          },
        ]}
        extras={[{ label: 'Signups', values: days.map((d) => d.signups) }]}
        annotations={markers}
        onAnnotationClick={(a) => {
          if (a.ref) void peek.open(a.ref);
        }}
        renderAnnotationTooltip={(a) => (
          <span className="inline-flex items-center gap-1.5">
            <span>{a.label}</span>
            {a.ref ? <EntityChip refId={a.ref} /> : null}
          </span>
        )}
      />
      {dated.length > 0 ? (
        <ul
          aria-label="Annotations"
          className="m-0 mt-2.5 flex list-none flex-wrap items-center gap-1.5 p-0"
        >
          {dated.map((a, i) => (
            <li
              key={a.id}
              className="inline-flex items-center gap-1.5 text-[12px] whitespace-nowrap text-fg-2"
            >
              <b className="font-mono text-fg">{i + 1}</b>
              <span>{legendText(a)}</span>
              {!a.restricted && a.ref ? <EntityChip refId={a.ref} /> : null}
            </li>
          ))}
        </ul>
      ) : null}
    </Panel>
  );
}
