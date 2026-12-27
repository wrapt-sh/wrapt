import { Link } from '@tanstack/react-router';
import { buttonVariants } from '@wrapt/ui';
import { importOf, importShare } from '../import-progress';
import type { RevenueSourceSummary, RevenueStatus } from '../types';

/** Nobody has set Revenue up in this project, and this person cannot (PRD-15 section 5.5). */
export function AwaitsSetup() {
  return (
    <div className="px-6 pt-5" role="status">
      <p className="text-md font-medium">No data yet</p>
      <p className="mt-1 max-w-[60ch] text-fg-2">An administrator can set up Revenue.</p>
    </div>
  );
}

/** `dc:revenue` is missing (D24): the page says so and shows nothing else. An admin can grant it. */
export function RevenueHidden({ admin }: { admin: boolean }) {
  return (
    <div className="px-6 pt-5" role="status">
      <p className="text-md font-medium">Revenue hidden</p>
      <p className="mt-1 max-w-[60ch] text-fg-2">
        Revenue figures are visible to people with the revenue data class.{' '}
        {admin
          ? 'As an admin, you can grant it to yourself in Admin › Grants.'
          : 'Ask an admin to grant it to you.'}
      </p>
      {admin && (
        <p className="mt-2">
          <Link
            to="/admin/$section"
            params={{ section: 'grants' }}
            className={buttonVariants({ size: 'sm' })}
          >
            Open Grants
          </Link>
        </p>
      )}
    </div>
  );
}

/** No Stripe source is connected: admins connect one, everybody else asks (D24). */
export function ConnectStripe({ admin }: { admin: boolean }) {
  return (
    <div className="px-6 pt-5">
      <p className="text-md font-medium">{admin ? 'Connect Stripe' : 'Ask a revenue admin'}</p>
      {admin ? (
        <>
          <p className="mt-1 max-w-[60ch] text-fg-2">
            Revenue reads your Stripe account: subscriptions, invoices, charges and refunds. Connect
            one and the first import starts at once.
          </p>
          <p className="mt-2">
            <Link to="/revenue" search={{ setup: 1 }} className={buttonVariants({ size: 'sm' })}>
              Set up Revenue
            </Link>
          </p>
        </>
      ) : (
        <p className="mt-1 max-w-[60ch] text-fg-2">
          No Stripe account is connected yet. A revenue admin can connect one.
        </p>
      )}
    </div>
  );
}

/** The first import has not produced a published build yet (D24): progress is the empty state. */
export function BackfillProgress({ status }: { status: RevenueStatus }) {
  const { sources } = status;
  const inFlight = status.in_flight_build?.status;
  const importing = (source: RevenueSourceSummary) => {
    const share = importShare(importOf(status, source));
    return share === undefined ? 'Importing' : `Importing, ${String(share)}%`;
  };
  return (
    <div className="px-6 pt-5" role="status">
      <p className="text-md font-medium">Importing your Stripe history</p>
      <p className="mt-1 max-w-[60ch] text-fg-2">
        The Revenue pages appear when the first build is published.
        {inFlight ? ` The build is ${inFlight}.` : ''}
      </p>
      <ul className="mt-3 grid max-w-[60ch] gap-1">
        {sources.map((source) => (
          <li key={source.key} className="flex items-center justify-between gap-3 text-md">
            <span>{source.label}</span>
            <span className="text-fg-3">
              {source.status === 'paused'
                ? 'Paused'
                : source.status === 'invalid_credentials'
                  ? 'Credentials need attention'
                  : source.last_backfill_at
                    ? 'Imported'
                    : importing(source)}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}
