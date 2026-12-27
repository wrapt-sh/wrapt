import { Link } from '@tanstack/react-router';
import { CreateAccountCard } from '@/shell/account/CreateAccountCard';
import { WriteNote } from '@/shell/states/WriteGate';
import { SectionFrame } from '../SectionFrame';
import { AccountCard } from './AccountCard';
import { MethodsCard } from './MethodsCard';
import { PasswordCard } from './PasswordCard';

/**
 * Settings > My account (ADR-0120 section 3): how you sign in. The password, the linked sign-in
 * methods and a way to the sessions list. Every role sees it; it only ever reads and changes the
 * signed-in person's own methods.
 */
export function AccountSection() {
  return (
    <SectionFrame
      title="My account"
      lead="How you sign in: your password, the providers linked to you and the devices signed in now."
    >
      <WriteNote />
      <CreateAccountCard />
      <PasswordCard />
      <MethodsCard />
      <AccountCard title="Sessions">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <p className="text-md text-fg-2">
            Devices that are signed in now, and how each one signed in.
          </p>
          <Link
            to="/settings/$section"
            params={{ section: 'sessions' }}
            className="text-md text-accent-ink underline underline-offset-2"
          >
            See sessions
          </Link>
        </div>
      </AccountCard>
    </SectionFrame>
  );
}
