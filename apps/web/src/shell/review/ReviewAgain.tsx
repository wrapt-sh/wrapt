import { Button } from '@wrapt/ui';
import { WriteGate } from '@/shell/states/WriteGate';
import type { Proposal } from './api';
import { valueText } from './DiffView';
import type { DecisionIssue } from './useDecision';

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function CurrentValues({ current }: { current: unknown }) {
  const entries: [string, unknown][] = object(current)
    ? Object.entries(current)
    : [['Current', current]];
  return (
    <dl className="grid grid-cols-[minmax(80px,1fr)_2fr] gap-x-3 gap-y-2 text-sm">
      {entries.map(([key, value]) => (
        <div key={key} className="contents">
          <dt className="font-medium">{key}</dt>
          <dd className="whitespace-pre-wrap break-words">{valueText(value)}</dd>
        </div>
      ))}
    </dl>
  );
}

export function snapshotFields(issue: DecisionIssue): string[] {
  const current =
    (issue.problem.kind === 'stale' || issue.problem.kind === 'revert_conflict') &&
    issue.problem.currentFields
      ? Object.keys(issue.problem.currentFields)
      : [];
  const edited =
    'edits' in issue.request.body && object(issue.request.body.edits)
      ? Object.keys(issue.request.body.edits)
      : [];
  return [...new Set([...current, ...edited])];
}

export function ReviewAgain({
  issue,
  proposal,
  pending,
  onRebase,
  onReject,
}: {
  issue: DecisionIssue;
  proposal: Proposal;
  pending: boolean;
  onRebase: () => void;
  onReject: () => void;
}) {
  const { problem, request } = issue;
  if (problem.kind !== 'stale') return null;
  const fields = problem.currentFields;
  const edits = 'edits' in request.body && object(request.body.edits) ? request.body.edits : {};
  const proposed =
    proposal.diff?.class === 'entity_patch'
      ? Object.fromEntries(
          proposal.diff.rows.map((r) => [r.field, { label: r.label, value: r.after }]),
        )
      : proposal.diff?.class === 'long_text'
        ? { [proposal.diff.field]: { label: proposal.diff.field, value: proposal.diff.after_md } }
        : {};
  const known =
    typeof problem.currentVersion === 'number' &&
    Number.isSafeInteger(problem.currentVersion) &&
    problem.currentVersion > 0 &&
    typeof problem.recoveryVersion === 'number' &&
    Number.isSafeInteger(problem.recoveryVersion) &&
    problem.recoveryVersion > 0;
  return (
    <section
      aria-label="Review again"
      className="space-y-3 rounded-md border border-line-2 bg-sunken p-3"
    >
      <h3 className="font-semibold">Review again</h3>
      <p className="text-sm text-fg-2">
        The target changed. Compare the current values with this proposal before deciding.
      </p>
      {fields ? (
        <div className="overflow-x-auto">
          <table className="w-full text-left text-sm">
            <caption className="sr-only">Current and proposed values</caption>
            <thead>
              <tr>
                {['Field', 'Current', 'Proposed'].map((label) => (
                  <th
                    key={label}
                    scope="col"
                    className="border-b border-line py-2 pr-3 font-medium"
                  >
                    {label}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {Object.entries(fields).map(([field, value]) => (
                <tr key={field} className="align-top">
                  <th scope="row" className="py-2 pr-3 font-medium">
                    {proposed[field]?.label ?? field}
                  </th>
                  <td className="py-2 pr-3 whitespace-pre-wrap break-words">{valueText(value)}</td>
                  <td className="py-2 whitespace-pre-wrap break-words">
                    {valueText(Object.hasOwn(edits, field) ? edits[field] : proposed[field]?.value)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        <CurrentValues current={problem.current} />
      )}
      {'note' in request.body && request.body.note && (
        <p className="text-sm whitespace-pre-wrap break-words">Note: {request.body.note}</p>
      )}
      {!known && (
        <p className="text-sm text-fg-2">The current version is unknown; reload and review again</p>
      )}
      <div className="flex flex-wrap gap-2">
        <WriteGate>
          {(blocked) => (
            <Button
              size="sm"
              variant="primary"
              disabled={blocked || pending || !known}
              onClick={onRebase}
            >
              {request.action === 'retry' ? 'Retry against current' : 'Approve against current'}
            </Button>
          )}
        </WriteGate>
        {request.action === 'approve' && (
          <WriteGate>
            {(blocked) => (
              <Button size="sm" disabled={blocked || pending} onClick={onReject}>
                Reject
              </Button>
            )}
          </WriteGate>
        )}
      </div>
    </section>
  );
}
