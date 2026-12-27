import { Pill } from '@wrapt/ui';
import { BadPill, WarnPill } from './pills';
import { hoursLeft, onboardingKind, type UserRow } from './rows';

const faint = 'text-fg-3';

/** The Onboarding column (mockup `obOnboardingCell`; plan T5, SHL-FR-121). */
export function OnboardingCell({ row }: { row: UserRow }) {
  const kind = onboardingKind(row);
  switch (kind) {
    case 'done':
      return <Pill variant="run">Done</Pill>;
    case 'invited': {
      if (row.kind !== 'invite') return null;
      const hours = hoursLeft(row.invite.expires_at);
      return (
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <Pill variant="sched">Invited</Pill>
          <span className={faint}>
            expires in {hours} {hours === 1 ? 'hour' : 'hours'}
          </span>
        </span>
      );
    }
    case 'expired':
      return <BadPill>Link expired</BadPill>;
    case 'gated': {
      if (row.kind !== 'user') return null;
      // `steps_total` counts the required steps the server lists for this person.
      const total = row.user.onboarding.steps_total ?? 0;
      if (total <= 0) return <Pill variant="idle">Onboarding</Pill>;
      const step = Math.min((row.user.onboarding.steps_done ?? 0) + 1, total);
      return (
        <Pill variant="idle">
          Onboarding: step {step} of {total}
        </Pill>
      );
    }
    case 'attention':
      return (
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <WarnPill>Needs attention</WarnPill>
          <span className={faint}>A required connection needs reconnect</span>
        </span>
      );
    case 'not_required':
      return (
        <span className={faint}>
          {row.kind === 'user' && row.user.role === 'guest'
            ? 'Not required for guests'
            : 'Not required'}
        </span>
      );
  }
}
