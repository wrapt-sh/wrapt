import { describe, expect, it } from 'vitest';
import { annotationBounds, chartAnnotations, datedAnnotations, legendText } from './annotations';
import type { Annotation } from './types';

const note = (over: Partial<Annotation>): Annotation =>
  ({
    id: 'a1',
    kind: 'experiment',
    label: 'AB-12 started on the homepage',
    at: '2026-09-15T08:30:00Z',
    ref: 'AB-12',
    restricted: false,
    ...over,
  }) as Annotation;

describe('web annotation markers', () => {
  it('asks for the report days: the first day to the day after the last', () => {
    expect(annotationBounds({ from: '2026-09-21', to: '2026-10-20' })).toEqual({
      from: '2026-09-21T00:00:00.000Z',
      to: '2026-10-21T00:00:00.000Z',
    });
  });

  it('numbers markers in date order and keeps those inside the chart days', () => {
    const items = [
      note({ id: 'b', at: '2026-10-08T10:00:00Z', ref: 'T-190', label: 'Blog post' }),
      note({ id: 'a', at: '2026-10-06T10:00:00Z' }),
      note({ id: 'c', at: '2026-09-01T10:00:00Z' }),
    ];
    const dated = datedAnnotations(items, ['2026-10-05', '2026-10-06', '2026-10-07', '2026-10-08']);
    expect(dated.map((a) => a.id)).toEqual(['a', 'b']);
  });

  it('draws a marker on its day; a restricted change opens nothing', () => {
    const marks = chartAnnotations([
      note({ at: '2026-10-06T23:59:00Z' }),
      note({ id: 'r', restricted: true, ref: null, label: 'x' }),
      note({ id: 'n', ref: null }),
    ]);
    expect(marks[0]).toMatchObject({ at: '2026-10-06', ref: 'AB-12', inert: false });
    expect(marks[1]).toMatchObject({ label: 'Restricted change', inert: true });
    expect(marks[2]).toMatchObject({ inert: true });
  });

  it('writes the legend date as the chart axis does', () => {
    expect(legendText(note({}))).toBe('Sep 15: AB-12 started on the homepage');
    expect(legendText(note({ restricted: true }))).toBe('Sep 15: Restricted change');
  });
});
