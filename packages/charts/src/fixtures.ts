import type { TimeSeries } from './TimeSeriesChart';

export const WEEKS = [
  '2026-07-27',
  '2026-08-03',
  '2026-08-10',
  '2026-08-17',
  '2026-08-24',
  '2026-08-31',
  '2026-09-07',
  '2026-09-14',
  '2026-09-21',
  '2026-09-28',
  '2026-10-05',
  '2026-10-12',
];
export const ACTIVATION = [24.1, 24.6, 25.0, 24.8, 25.3, 25.1, 25.6, 25.9, 26.2, 30.4, 32.1, 33.6];
export const SIGNUPS = [182, 188, 193, 205, 211, 218, 224, 233, 241, 262, 281, 298];

export const pct = (v: number) => `${v.toFixed(1)}%`;

export function activation(): TimeSeries {
  return {
    id: 'act',
    label: 'Activation rate',
    slot: 1,
    data: WEEKS.map((x, i) => ({ x, y: ACTIVATION[i] as number })),
  };
}

export function signups(): TimeSeries {
  return {
    id: 'sign',
    label: 'Signups',
    slot: 2,
    data: WEEKS.map((x, i) => ({ x, y: SIGNUPS[i] as number })),
  };
}

export const ANNOTATIONS = [
  { at: '2026-08-17', ref: 'T-195', label: 'Server-side CLI ingestion' },
  { at: '2026-09-28', ref: 'T-197', label: 'Faster report generation shipped' },
];
