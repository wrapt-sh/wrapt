import { buttonVariants } from '@wrapt/ui';
import {
  AuthCard,
  AuthFine,
  AuthNote,
  AuthPage,
  AuthText,
} from '@/shell/onboarding/public/AuthCard';
import { formatDate } from '@/shell/settings/format';
import { safeOrigin, type MovedFacts } from './refusal';

const DAY_MS = 86_400_000;
/** From this many days before the copy is deleted, an unconfirmed move gets the warning. */
export const WARN_DAYS = 7;

export type MovedProps = MovedFacts & {
  /** Tests: the clock. */
  now?: () => number;
};

/**
 * "Wrapt has moved" (mockup `VIEWS.moved`): this computer answers `410 moved` to everything, and
 * the problem names the new address, the deletion date of the copy kept here and whether the new
 * server confirmed the move. A full page without the shell, like `OutdatedClient`. An older server
 * sends only the address: the page then says nothing about confirmation.
 */
export function MovedPage({ movedTo, fallbackDeleteAt, commitAcked, now = Date.now }: MovedProps) {
  const origin = safeOrigin(movedTo);
  const deleteAt = fallbackDeleteAt === undefined ? undefined : Date.parse(fallbackDeleteAt);
  const known = deleteAt !== undefined && !Number.isNaN(deleteAt);
  const date = known ? formatDate(fallbackDeleteAt) : undefined;
  const unconfirmed = commitAcked === false;
  const warn = unconfirmed && known && deleteAt - now() <= WARN_DAYS * DAY_MS;
  return (
    <AuthPage>
      <AuthCard>
        <AuthText title="Wrapt has moved">
          {origin === undefined
            ? 'This Wrapt now runs on another server. Ask the person who moved it for the new address.'
            : `This Wrapt now runs at ${origin}. Sign in there; your one-time link works if you were given one.`}
        </AuthText>
        {unconfirmed ? (
          <AuthNote tone="warn" role="status">
            <span>
              <b>The new server has not confirmed the move yet.</b>{' '}
              {warn ? (
                <>
                  The copy here is deleted on {date}. Run <code>wrapt-server move reopen</code> on
                  this computer to take Wrapt back if the new server is gone, or{' '}
                  <code>wrapt-server move accept</code> on the new server to confirm the move if it
                  is waiting.
                </>
              ) : date === undefined ? (
                <>
                  Check again in a few minutes. If it stays like this,{' '}
                  <code>wrapt-server move reopen</code> takes Wrapt back here.
                </>
              ) : (
                <>
                  Check again in a few minutes. The copy here is deleted on {date}. If it stays like
                  this, <code>wrapt-server move reopen</code> takes Wrapt back here.
                </>
              )}
            </span>
          </AuthNote>
        ) : null}
        {origin === undefined ? null : (
          <a
            href={origin}
            className={`${buttonVariants({ variant: 'primary' })} h-[34px] w-full justify-center text-base`}
          >
            Open {origin}
          </a>
        )}
        <AuthFine>
          {date === undefined
            ? 'The copy on this computer is kept for up to 30 days, then deleted.'
            : `The copy on this computer is deleted on ${date}.`}
        </AuthFine>
      </AuthCard>
    </AuthPage>
  );
}
