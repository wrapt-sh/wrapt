export type ReadOnlyWhy = 'role' | 'too_large' | 'disabled';

const LINES: Record<ReadOnlyWhy, string> = {
  role: 'You can view this page',
  too_large: 'This page is over the size limit and is read-only',
  disabled: 'Notes is turned off',
};

/**
 * Why a page is read-only (D8), the non-blocking large-page warning, and the line after the
 * server kept less than the person typed (the access changed while changes were unsaved).
 */
export function AccessNotice({
  readOnly,
  large,
  rejected,
}: {
  readOnly: ReadOnlyWhy | null;
  large: boolean;
  rejected: boolean;
}) {
  if (readOnly === null && !large && !rejected) return null;
  return (
    <div className="flex flex-col gap-1 text-sm text-fg-2">
      {rejected && (
        <p role="status" className="font-medium text-fg">
          Your access changed. Changes that were not saved yet were not kept.
        </p>
      )}
      {readOnly !== null && <p role="status">{LINES[readOnly]}</p>}
      {large && (
        <p role="status">
          This page is getting large. Editing may become slow; consider splitting it.
        </p>
      )}
    </div>
  );
}
