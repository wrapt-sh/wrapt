import { formatDuration, formatTokens, successText } from '../format';
import type { LoopStats } from '../types';

function Tile({ label, value }: { label: string; value: string }) {
  return (
    <div
      role="group"
      aria-label={label}
      className="flex min-w-0 flex-col gap-0.5 border-t border-line px-4 pt-[13px] pb-3 first:border-t-0 min-[760px]:border-t-0 min-[760px]:border-l min-[760px]:first:border-l-0"
    >
      <span className="text-sm text-fg-2">{label}</span>
      <span
        data-testid="stat-value"
        className="text-[22px] leading-tight font-semibold tracking-[-0.02em]"
      >
        {value}
      </span>
    </div>
  );
}

/**
 * The four tiles of the last 7 days (mockup `.stats`, D7): runs, succeeded, the typical run and
 * tokens (in place of the mockup's cost).
 */
export function Stats({ stats }: { stats: LoopStats }) {
  return (
    <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface shadow-sm">
      <Tile label="Runs, last 7 days" value={String(stats.runs)} />
      <Tile label="Succeeded" value={successText(stats)} />
      <Tile label="Typical run" value={formatDuration(stats.median_duration_ms)} />
      <Tile label="Tokens, last 7 days" value={formatTokens(stats.tokens)} />
    </div>
  );
}
