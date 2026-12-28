import { Link } from '@tanstack/react-router';
import { useCurrentUser } from '@/shell/sdk';
import { useSeenEvents } from './use-seen-events';

/**
 * The empty state of Metrics and Funnels while no dashboard exists. A dashboard is made by an admin
 * or by an agent (there is no "new dashboard" button), so the text says so and points to the tabs
 * that work without one. While no event was seen, an admin can open the setup
 * from here, which connects an app.
 */
export function NoDashboard({ what }: { what: string }) {
  const admin = useCurrentUser().role === 'admin';
  const seen = useSeenEvents(admin);
  return (
    <div className="flex max-w-prose flex-col gap-1 text-md">
      <p className="font-medium text-fg">There is no dashboard yet</p>
      <p className="text-fg-3">
        {what} show up here once an admin or an agent sets up the first dashboard; ask an agent in a
        thread to build one. Meanwhile you can look at events in{' '}
        <Link to="/product/explore" className="text-accent-ink hover:underline">
          Explore
        </Link>{' '}
        or browse the{' '}
        <Link to="/product/catalog" className="text-accent-ink hover:underline">
          metric catalog
        </Link>
        .
      </p>
      {admin && seen === false ? (
        <p>
          <Link to="/product" search={{ setup: 1 }} className="text-accent-ink hover:underline">
            Set up Product analytics
          </Link>
        </p>
      ) : null}
    </div>
  );
}
