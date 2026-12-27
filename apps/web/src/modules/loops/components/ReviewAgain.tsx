import { Button } from '@wrapt/ui';
import type { StaleState } from '../hooks/useDecisions';
import type { Proposal } from '../proposals';
import { valueText } from '../review-model';

/** What the proposal says per field: the label and the value (a reviewer's edit wins). */
function proposedFields(
  proposal: Proposal,
  edits: Record<string, unknown> | undefined,
): Record<string, { label: string; value: unknown }> {
  const diff = proposal.diff;
  const base: Record<string, { label: string; value: unknown }> =
    diff?.class === 'entity_patch'
      ? Object.fromEntries(diff.rows.map((r) => [r.field, { label: r.label, value: r.after }]))
      : diff?.class === 'long_text'
        ? { [diff.field]: { label: 'Text', value: diff.after_md } }
        : {};
  for (const [field, value] of Object.entries(edits ?? {})) {
    base[field] = { label: base[field]?.label ?? field, value };
  }
  return base;
}

/**
 * *Review again* (D8, ADR-0021): the target changed since the agent proposed. It shows what the
 * target holds now beside what is proposed, and approving again names the target's version.
 * Without a known current version the person reloads first.
 */
export function ReviewAgain({
  proposal,
  state,
  busy,
  canDecide,
  onApprove,
  onReject,
}: {
  proposal: Proposal;
  state: StaleState;
  busy: boolean;
  canDecide: boolean;
  onApprove: () => void;
  onReject: () => void;
}) {
  const proposed = proposedFields(proposal, state.edits);
  const current = state.current;
  const known = current !== undefined && (state.proposalVersion ?? proposal.version) > 0;
  return (
    <section
      aria-label="Review again"
      className="flex flex-col gap-2.5 rounded-md border border-line-2 bg-sunken p-3 text-left"
    >
      <h4 className="text-md font-semibold">Review again</h4>
      <p className="text-sm text-fg-2">
        The target changed since this was proposed. Compare what it holds now with the proposal.
      </p>
      {current ? (
        <table aria-label="Current and proposed values" className="w-full text-left text-sm">
          <thead>
            <tr className="text-fg-3">
              <th className="py-1 pr-3 font-medium">Field</th>
              <th className="py-1 pr-3 font-medium">Current</th>
              <th className="py-1 font-medium">Proposed</th>
            </tr>
          </thead>
          <tbody>
            {Object.entries(current.fields).map(([field, value]) => (
              <tr key={field} className="align-top">
                <th scope="row" className="py-1 pr-3 font-medium">
                  {proposed[field]?.label ?? field}
                </th>
                <td className="py-1 pr-3 break-words whitespace-pre-wrap">{valueText(value)}</td>
                <td className="py-1 break-words whitespace-pre-wrap">
                  {valueText(proposed[field]?.value)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <p className="text-sm text-fg-2">
          The current value is not known. Reload the page and review again.
        </p>
      )}
      {canDecide ? (
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="primary" disabled={busy || !known} onClick={onApprove}>
            Approve against current
          </Button>
          <Button size="sm" disabled={busy} onClick={onReject}>
            Reject
          </Button>
        </div>
      ) : null}
    </section>
  );
}
