import { formatDay, type ChartAnnotation } from '@wrapt/charts';
import type { Annotation } from './types';

/*
 * Annotation markers on the Overview chart (DT6b W, ADR-0069): the product annotations of the
 * property's namespace, drawn as the numbered markers of the Product analytics charts. Modules
 * cannot import each other (ADR-0020), so this mirrors the product module's `chartAnnotations`
 * and `AnnotationLegend` for a daily chart. Pure and unit-tested.
 */

/** The query range of a report: its first day to the day after its last, as UTC midnights. */
export function annotationBounds(range: { from: string; to: string }): {
  from: string;
  to: string;
} {
  const day = 86_400_000;
  return {
    from: new Date(`${range.from}T00:00:00Z`).toISOString(),
    to: new Date(Date.parse(`${range.to}T00:00:00Z`) + day).toISOString(),
  };
}

const dayOf = (at: string): string => new Date(Date.parse(at)).toISOString().slice(0, 10);

/** The annotations inside the chart's days, in date order: the order of the numbers. */
export function datedAnnotations(
  items: readonly Annotation[],
  days: readonly string[],
): Annotation[] {
  const shown = new Set(days);
  return items
    .filter((a) => shown.has(dayOf(a.at)))
    .sort((a, b) => Date.parse(a.at) - Date.parse(b.at));
}

/** The chart's markers, numbered by position; a restricted or ref-less change opens nothing. */
export function chartAnnotations(dated: readonly Annotation[]): ChartAnnotation[] {
  return dated.map((a) => ({
    at: dayOf(a.at),
    label: a.restricted ? 'Restricted change' : a.label,
    ref: a.restricted ? undefined : (a.ref ?? undefined),
    inert: a.restricted || !a.ref,
  }));
}

/** A legend entry without its ref chip: `Sep 15: AB-12 started on the homepage`. */
export function legendText(a: Pick<Annotation, 'at' | 'label' | 'restricted'>): string {
  return `${formatDay(new Date(`${dayOf(a.at)}T00:00:00Z`), { grain: 'day' })}: ${
    a.restricted ? 'Restricted change' : a.label
  }`;
}
