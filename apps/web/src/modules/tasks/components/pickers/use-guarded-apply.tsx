import { useWriteState } from '@/shell/sdk';
import type { ReactNode } from 'react';
import type { ApplyProperty } from './picker-types';

/** `onApply` that does nothing while writes are off (offline, maintenance), plus the reason. */
export function useGuardedApply(onApply: ApplyProperty): {
  apply: ApplyProperty;
  disabled: boolean;
  notice: ReactNode;
} {
  const write = useWriteState();
  return {
    apply: (fields, body) => {
      if (write.disabled) return;
      if (body) onApply(fields, body);
      else onApply(fields);
    },
    disabled: write.disabled,
    notice: write.label ? (
      <p role="status" className="px-3 py-2 text-sm text-fg-2">
        {write.label}
      </p>
    ) : null,
  };
}
