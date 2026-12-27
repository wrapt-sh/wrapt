import { Button } from '@wrapt/ui';
import { EntityChip } from '@/shell/sdk';
import type { Decisions } from '../hooks/useDecisions';
import { confidenceText, patchRows, rowConfidence, valueText, type Shown } from '../review-model';
import { ReviewAgain } from './ReviewAgain';

const TH =
  'border-b border-line px-2.5 py-1.5 text-left text-[11.5px] font-medium whitespace-nowrap text-fg-3';
const TD = 'border-b border-line px-2.5 py-2 align-middle group-data-[selected=true]/g:bg-hover';

/**
 * The field proposals of a loop (mockup `.tbl`, D8): one table, grouped by proposal. Every row of
 * a proposal is a row of the table, so the person sees all a decision applies; the proposal has
 * one *Accept* and one *Reject* beside its rows.
 */
export function ReviewTable({
  items,
  selected,
  titles,
  decisions,
  mayDecide,
  onSelect,
  onReject,
  register,
}: {
  items: readonly Shown[];
  selected: string | undefined;
  titles: ReadonlyMap<string, string>;
  decisions: Decisions;
  mayDecide: (shown: Shown) => boolean;
  onSelect: (key: string) => void;
  onReject: (shown: Shown) => void;
  register: (key: string, element: HTMLElement | null) => void;
}) {
  return (
    <div className="overflow-x-auto rounded-lg border border-line bg-surface shadow-sm">
      <table aria-label="Proposed field changes" className="w-full border-collapse text-[12.5px]">
        <thead>
          <tr>
            <th className={TH}>Company</th>
            <th className={TH}>Field</th>
            <th className={TH}>Now</th>
            <th className={TH}>Proposed</th>
            <th className={TH}>Source</th>
            <th className={`${TH} text-right`}>Confidence</th>
            <th className={TH}>
              <span className="sr-only">Decision</span>
            </th>
          </tr>
        </thead>
        {items.map((shown) => {
          const { proposal } = shown;
          const rows = patchRows(proposal);
          const target = proposal.target_ref;
          const decide = mayDecide(shown);
          const busy = decisions.busy.has(proposal.key);
          const stale = decisions.stale.get(proposal.key);
          return (
            <tbody
              key={proposal.key}
              ref={(element) => {
                register(proposal.key, element);
              }}
              aria-label={`Proposal ${proposal.key}`}
              data-selected={selected === proposal.key ? 'true' : 'false'}
              tabIndex={-1}
              onFocus={() => {
                onSelect(proposal.key);
              }}
              className="group/g outline-none [&:last-child>tr:last-child>td]:border-b-0"
            >
              {rows.map((row, i) => {
                const edited = row.proposed !== undefined;
                return (
                  <tr key={row.field + String(i)}>
                    <td className={TD}>
                      {target ? <EntityChip refId={target} title={titles.get(target)} /> : '–'}
                    </td>
                    <td className={TD}>{row.label}</td>
                    <td className={`${TD} text-fg-2`}>{valueText(row.before)}</td>
                    <td className={TD}>
                      <b className="font-medium">{valueText(row.after)}</b>
                      {edited ? (
                        <div className="text-[11.5px] text-fg-2">{`edited from ${valueText(row.proposed)}`}</div>
                      ) : null}
                    </td>
                    <td className={`${TD} min-w-45 text-[12px] text-fg-2`}>
                      {row.source?.label ?? '–'}
                      {row.source?.quote ? (
                        <div className="text-fg-2">{`“${row.source.quote}”`}</div>
                      ) : null}
                    </td>
                    <td className={`${TD} text-right tabular-nums`}>
                      {confidenceText(rowConfidence(row, proposal))}
                    </td>
                    {i === 0 ? (
                      <td rowSpan={rows.length} className={`${TD} whitespace-nowrap`}>
                        {decide ? (
                          <div className="flex flex-col items-start gap-1.5">
                            <div className="flex gap-2">
                              <Button
                                size="sm"
                                variant="primary"
                                disabled={busy}
                                onClick={() => void decisions.approve(shown)}
                              >
                                Accept
                              </Button>
                              <Button
                                size="sm"
                                disabled={busy}
                                onClick={() => {
                                  onReject(shown);
                                }}
                              >
                                Reject
                              </Button>
                            </div>
                            {rows.length > 1 ? (
                              <span className="text-[11.5px] text-fg-2">{`Decides all ${String(rows.length)} fields`}</span>
                            ) : null}
                          </div>
                        ) : null}
                      </td>
                    ) : null}
                  </tr>
                );
              })}
              {stale ? (
                <tr>
                  <td colSpan={7} className={`${TD} bg-surface`}>
                    <ReviewAgain
                      proposal={proposal}
                      state={stale}
                      busy={busy}
                      canDecide={decide}
                      onApprove={() => void decisions.approveAgain(shown)}
                      onReject={() => {
                        onReject(shown);
                      }}
                    />
                  </td>
                </tr>
              ) : null}
            </tbody>
          );
        })}
      </table>
    </div>
  );
}
