import { Icon } from '@wrapt/ui';
import { Flag, FlaskConical } from 'lucide-react';
import type { ChipIconProps } from '@/shell/sdk';

const EXPERIMENT_TONE: Record<string, string> = {
  running: 'text-good-ink',
  review: 'text-warn-ink',
  draft: 'text-fg-3',
  stopped: 'text-fg-3',
  decided: 'text-fg-3',
  archived: 'text-fg-3',
};

/** The chip glyph of an `AB-n` ref: the flask, toned by the test's status (running green). */
export function ExperimentChipIcon({ status }: ChipIconProps) {
  return (
    <span
      data-status={status ?? undefined}
      className={`inline-flex ${(status && EXPERIMENT_TONE[status]) || 'text-fg-3'}`}
    >
      <Icon icon={FlaskConical} size={12} />
    </span>
  );
}

/** The chip glyph of an `FF-n` ref: the flag, bad-toned while its kill switch is on. */
export function FlagChipIcon({ status }: ChipIconProps) {
  return (
    <span
      data-status={status ?? undefined}
      className={`inline-flex ${status === 'killed' ? 'text-bad-ink' : 'text-fg-3'}`}
    >
      <Icon icon={Flag} size={12} />
    </span>
  );
}
