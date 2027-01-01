import { MAIL_COPY } from '../mail/copy';
import type { Proposal } from './api';
import { OUTCOME_UNKNOWN } from './model';

/** What to do after an operation of which nobody knows whether it took effect; nothing for any other. */
export function UnknownOutcome({ proposal: p }: { proposal: Proposal }) {
  if (p.error?.code !== OUTCOME_UNKNOWN) return null;
  const mail = !__WRAPT_CORE__ && p.kind === 'outreach.send';
  return (
    <p className="font-medium text-fg">
      {mail
        ? MAIL_COPY.unknownOutcome
        : 'Nobody knows whether this was done. Check the record before you propose it again.'}
    </p>
  );
}
