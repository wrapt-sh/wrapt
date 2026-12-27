import { cn, Input, Pill } from '@wrapt/ui';
import { Panel, TD, TH } from '@/shell/sdk';
import type { PricingRule, StageHint } from '../pricing-api';
import type { Pipeline } from '../types';

/** The hint beside an open stage: what the closed deals suggest, with Apply, or why there is none. */
function HintCell({
  stage,
  hint,
  current,
  onApply,
}: {
  stage: string;
  hint: StageHint | undefined;
  current: number;
  onApply: (pct: number) => void;
}) {
  if (!hint) return null;
  if (hint.suggested_pct === null || hint.suggested_pct === undefined)
    return (
      <span className="text-fg-3">
        Not enough history yet ({hint.closed} of {hint.min_closed})
      </span>
    );
  const pct = hint.suggested_pct;
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <span className="text-fg-3">
        History suggests {pct} % (from {hint.closed} closed deals)
      </span>
      {pct === current ? (
        <Pill variant="ship">Applied</Pill>
      ) : (
        <button
          type="button"
          className="inline-flex h-control-sm items-center rounded-sm border border-line-2 bg-surface px-2 text-sm font-medium text-fg shadow-sm hover:bg-hover"
          aria-label={`Apply ${String(pct)} % to ${stage}`}
          onClick={() => {
            onApply(pct);
          }}
        >
          Apply
        </button>
      )}
    </span>
  );
}

/**
 * "Win probability by stage": open stages are editable with the history hint beside them; won and
 * lost are fixed at 100 and 0. A hint only suggests; Apply edits the draft and saving is the
 * explicit step (ADR-0111, "The history hint").
 */
export function StageProbabilities({
  stages,
  rule,
  hints,
  onChange,
  onApply,
}: {
  stages: Pipeline['stages'];
  rule: PricingRule;
  hints: readonly StageHint[];
  onChange: (stage: string, pct: number) => void;
  /** A hint's Apply: the same edit, and the screen says it is not saved yet. */
  onApply: (stage: string, pct: number) => void;
}) {
  const given = rule.stage_probabilities ?? {};
  return (
    <Panel
      title="Win probability by stage"
      note="Ladder default: open stages from 10 % to 80 %, won 100 %, lost 0 %. History only suggests; nothing changes until you apply it"
    >
      <div className="-mx-1 overflow-x-auto">
        <table className="w-full border-collapse text-left">
          <thead>
            <tr>
              <th className={TH}>Stage</th>
              <th className={TH}>Kind</th>
              <th className={cn(TH, 'text-right')}>Win probability</th>
              <th className={TH}>History (last 12 months)</th>
            </tr>
          </thead>
          <tbody>
            {stages.map((stage) => {
              const open = stage.kind === 'open';
              const pct = open ? (given[stage.key] ?? 0) : stage.kind === 'won' ? 100 : 0;
              return (
                <tr key={stage.key} className="group/row">
                  <td className={TD}>{stage.name}</td>
                  <td className={cn(TD, 'text-fg-2')}>{stage.kind}</td>
                  <td className={cn(TD, 'text-right')}>
                    {open ? (
                      <span className="inline-flex items-center gap-1">
                        <Input
                          className="w-[70px] text-right font-mono"
                          inputMode="numeric"
                          aria-label={`${stage.name} win probability`}
                          value={String(pct)}
                          onChange={(event) => {
                            const n = Number(event.target.value.replace(/[^\d]/g, ''));
                            onChange(stage.key, Math.min(100, Number.isFinite(n) ? n : 0));
                          }}
                        />{' '}
                        %
                      </span>
                    ) : (
                      <>
                        <span className="font-mono">{pct} %</span>{' '}
                        <span className="text-fg-3">fixed</span>
                      </>
                    )}
                  </td>
                  <td className={TD}>
                    {open ? (
                      <HintCell
                        stage={stage.name}
                        hint={hints.find((h) => h.stage === stage.key)}
                        current={pct}
                        onApply={(next) => {
                          onApply(stage.key, next);
                        }}
                      />
                    ) : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </Panel>
  );
}
