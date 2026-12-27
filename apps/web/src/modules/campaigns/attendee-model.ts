import { isClosed } from './model';
import type { AttendeeImport, Campaign, ImportAttendees } from './types';

/** The import limits of the contract: 1 MiB of CSV, a label of 1 to 200 characters. */
export const MAX_CSV_BYTES = 1024 * 1024;
export const MAX_LABEL = 200;

/** The import is offered on webinar and event campaigns until they are closed. */
export const showsImport = (campaign: Pick<Campaign, 'type' | 'status'>): boolean =>
  (campaign.type === 'webinar' || campaign.type === 'event') && !isClosed(campaign);

/** A chosen file, checked before it is read: a .csv name or a text/csv type, 1 byte to 1 MiB. */
export function csvFileProblem(file: {
  name: string;
  type: string;
  size: number;
}): string | undefined {
  const isCsv = file.name.toLowerCase().endsWith('.csv') || file.type === 'text/csv';
  if (!isCsv) return 'Choose a CSV file (.csv).';
  if (file.size === 0) return 'The file is empty.';
  if (file.size > MAX_CSV_BYTES) return 'The file is larger than 1 MiB.';
  return undefined;
}

export function labelProblem(label: string): string | undefined {
  const text = label.trim();
  if (text === '') return 'Say where the list comes from.';
  if (text.length > MAX_LABEL) return `Keep the source label to ${String(MAX_LABEL)} characters.`;
  return undefined;
}

export function urlProblem(url: string): string | undefined {
  const text = url.trim();
  if (text === '') return undefined;
  return /^https?:\/\/\S+$/i.test(text)
    ? undefined
    : 'The link must start with http:// or https://.';
}

export interface ImportForm {
  csv: string;
  label: string;
  url: string;
}

/** The request body: the label trimmed, an empty link as `null`. */
export const importBody = (form: ImportForm, dryRun: boolean): ImportAttendees => ({
  csv: form.csv,
  source_label: form.label.trim(),
  url: form.url.trim() === '' ? null : form.url.trim(),
  dry_run: dryRun,
});

const REASON_TEXT: Readonly<Record<string, string>> = {
  missing_email: 'No email address',
  bad_email: 'Not an email address',
  duplicate_in_file: 'The same email appears earlier in the file',
};

export const invalidReasonText = (reason: string): string =>
  REASON_TEXT[reason] ?? 'The row could not be read';

/** The result as label and value pairs (the mockup's finished panel). */
export function summaryLines(result: AttendeeImport): [string, string][] {
  const lines: [string, string][] = [
    ['Linked', String(result.linked.length)],
    ['Already linked', String(result.already_linked.length)],
    ['Suggested', `${String(result.suggested.length)} (not created)`],
    ['Invalid', String(result.invalid.length)],
  ];
  if (result.erased > 0) lines.push(['Skipped, erased people', String(result.erased)]);
  return lines;
}
