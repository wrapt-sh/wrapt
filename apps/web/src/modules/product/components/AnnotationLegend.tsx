import { legendDate } from '../format';
import type { Annotation, Grain } from '../types';
import { RefChip } from './RefChip';

/** The mockup's legend row under the chart: `1 Week of Aug 17: Server-side CLI ingestion T-195`. */
export function AnnotationLegend({
  annotations,
  grain,
}: {
  annotations: readonly Annotation[];
  grain: Grain;
}) {
  if (annotations.length === 0) return null;
  return (
    <ul
      aria-label="Annotations"
      className="m-0 mt-2.5 flex list-none flex-wrap items-center gap-1.5 p-0"
    >
      {annotations.map((a, i) => (
        <li
          key={a.id}
          className="inline-flex items-center gap-1.5 text-[12px] whitespace-nowrap text-fg-2"
        >
          <b className="font-mono text-fg">{i + 1}</b>
          <span>
            {legendDate(a.at, grain)}: {a.restricted ? 'Restricted change' : a.label}
          </span>
          {!a.restricted && a.ref ? <RefChip refId={a.ref} /> : null}
        </li>
      ))}
    </ul>
  );
}
