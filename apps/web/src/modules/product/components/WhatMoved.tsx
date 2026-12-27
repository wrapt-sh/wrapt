import { cn } from '@wrapt/ui';
import { Panel, usePluginEnabled } from '@/shell/sdk';
import { confidenceText, effectText, effectTone } from '../format';
import type { Annotation, ImpactReadout, MetricFormat, RestrictedChange } from '../types';
import { RefChip } from './RefChip';

export interface WhatMovedProps {
  /** The metric's name in lower case, for the title. */
  metricName: string;
  format: MetricFormat;
  direction: string | null | undefined;
  readouts: readonly ImpactReadout[];
  annotations: readonly Annotation[];
  /** Changes the caller may not see: placeholders without numbers, after the readouts. */
  restricted?: readonly RestrictedChange[];
}

/** The A/B module's new-test route does not exist in the SPA yet; its list is the nearest page. */
export const AB_HREF = '/ab';

const GRID =
  'grid grid-cols-[minmax(0,1fr)_90px_minmax(120px,240px)] items-center gap-2.5 border-t border-line py-[9px] text-[12.5px] first:border-t-0 max-[900px]:grid-cols-[minmax(0,1fr)_70px] max-[900px]:[&>:last-child]:hidden';

/**
 * "What moved <metric>" (mockup `vProduct`, PRD-07 §6): the changes in the range, each with its
 * observational effect on this metric. Rows are the server's ranked order; effects are never
 * summed, and a restricted change carries no numbers.
 */
export function WhatMoved({
  metricName,
  format,
  direction,
  readouts,
  annotations,
  restricted = [],
}: WhatMovedProps) {
  const byId = new Map(annotations.map((a) => [a.id, a]));
  return (
    <Panel title={`What moved ${metricName}`} note="Each change is tied to its task or test">
      {readouts.length === 0 && restricted.length === 0 ? (
        <p className="py-2 text-fg-3">No changes in this range.</p>
      ) : (
        <ul className="m-0 list-none p-0">
          {readouts.map((readout) => (
            <Row
              key={`${readout.annotation_id}:${readout.metric_key}`}
              readout={readout}
              annotation={byId.get(readout.annotation_id)}
              format={format}
              direction={direction}
            />
          ))}
          {restricted.map((change) => (
            <li key={change.annotation_id} className={GRID}>
              <div className="flex min-w-0 items-center gap-2">
                <span className="truncate">Restricted change</span>
              </div>
              <span />
              <span />
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}

function Row({
  readout,
  annotation,
  format,
  direction,
}: {
  readout: ImpactReadout;
  annotation: Annotation | undefined;
  format: MetricFormat;
  direction: string | null | undefined;
}) {
  // The A/B screens belong to the A/B Tests plugin (PL7): with it off the hint is plain text.
  const abOn = usePluginEnabled('ab-tests');
  const restricted = annotation?.restricted === true;
  const ref = restricted ? undefined : (annotation?.ref ?? undefined);
  const label = restricted ? 'Restricted change' : (annotation?.label ?? 'Change');
  const cell = (
    <div className="flex min-w-0 items-center gap-2">
      {ref ? <RefChip refId={ref} /> : null}
      <span className="truncate">{label}</span>
    </div>
  );
  if (restricted) {
    return (
      <li className={GRID}>
        {cell}
        <span />
        <span />
      </li>
    );
  }

  const numbers = readout.estimate != null && readout.status !== 'pending';
  const tone =
    readout.no_clear_change === true ? 'muted' : effectTone(direction, readout.estimate ?? 0);
  const worth = readout.flags.includes('worth_ab_test');
  return (
    <li className={GRID}>
      {cell}
      <b
        className={cn(
          'font-semibold',
          numbers && tone === 'good' && 'text-good-ink',
          numbers && tone === 'bad' && 'text-bad-ink',
          (!numbers || tone === 'muted') && 'text-fg-2',
        )}
      >
        {numbers && readout.estimate != null ? effectText(format, readout.estimate) : '–'}
      </b>
      <span className="text-[12px] text-fg-3">
        {readout.status === 'pending'
          ? 'pending'
          : numbers
            ? confidenceText(format, readout)
            : 'insufficient data'}
        {worth ? (
          <>
            {' '}
            {abOn ? (
              <a href={AB_HREF} className="text-accent-ink hover:underline">
                Worth an A/B test
              </a>
            ) : (
              'Worth an A/B test'
            )}
          </>
        ) : null}
      </span>
    </li>
  );
}
