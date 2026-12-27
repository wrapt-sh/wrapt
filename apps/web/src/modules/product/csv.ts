import { downloadBlob } from '@/shell/sdk';

const csvField = (v: string): string => (/[",\r\n]/.test(v) ? `"${v.replaceAll('"', '""')}"` : v);

/** A CSV file, CRLF-separated; a field with a comma, a quote or a newline is quoted. */
export function toCsv(header: readonly string[], rows: readonly (readonly string[])[]): string {
  return `${[header, ...rows].map((r) => r.map(csvField).join(',')).join('\r\n')}\r\n`;
}

/** `explore-trend-acme-app.csv`: the parts as one slug each, empty ones left out. */
export function csvName(parts: readonly string[]): string {
  const slug = (s: string): string => s.replaceAll(/[^A-Za-z0-9]+/g, '-').replaceAll(/^-|-$/g, '');
  return `${parts
    .map(slug)
    .filter((p) => p !== '')
    .join('-')}.csv`;
}

/** The one way every table of the Product module is exported (PRD-07 §2.3). */
export function downloadCsv(
  name: readonly string[],
  header: readonly string[],
  rows: readonly (readonly string[])[],
): void {
  downloadBlob(new Blob([toCsv(header, rows)], { type: 'text/csv;charset=utf-8' }), csvName(name));
}
