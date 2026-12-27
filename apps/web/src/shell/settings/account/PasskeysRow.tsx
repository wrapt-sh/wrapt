import { Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { KeyRound } from 'lucide-react';

/** "3 passkeys registered", "1 passkey registered" or "No passkeys yet". */
const summary = (count: number): string => {
  if (count === 0) return 'No passkeys yet';
  return `${String(count)} ${count === 1 ? 'passkey' : 'passkeys'} registered`;
};

/**
 * The passkeys row of My account (OS6g-2 plan D8, filled in by OS6h's seam). `MethodsCard` renders
 * it from the passkey list query: nothing until `enabled` is true (the method is on for the
 * workspace), then the number of the person's passkeys and a link to Settings > Passkeys, where
 * they are added, renamed and removed.
 */
export function PasskeysRow({ enabled = false, count }: { enabled?: boolean; count?: number }) {
  if (!enabled) return null;
  return (
    <div className="flex flex-wrap items-center gap-3 rounded-md border border-line px-3 py-2.5">
      <span
        aria-hidden="true"
        className="grid size-[26px] flex-none place-items-center rounded-[7px] border border-line bg-sunken text-fg-2"
      >
        <Icon icon={KeyRound} size={14} />
      </span>
      <div className="flex min-w-0 flex-1 flex-col">
        <b className="font-medium">Passkeys</b>
        <span className="text-sm text-fg-2">
          {count === undefined ? 'Sign in with your device, without a password.' : summary(count)}
        </span>
      </div>
      <Link
        to="/settings/$section"
        params={{ section: 'passkeys' }}
        className="text-md text-accent-ink underline underline-offset-2"
      >
        Manage passkeys
      </Link>
    </div>
  );
}
