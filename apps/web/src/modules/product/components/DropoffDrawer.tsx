import {
  Button,
  Drawer,
  DrawerBody,
  DrawerClose,
  DrawerContent,
  DrawerTitle,
  Icon,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { X } from 'lucide-react';
import { useCurrentUser } from '@/shell/sdk';
import { adHocQuery } from '../api';
import { stepLabel } from '../insight';
import type { Dropoff, FunnelQuery } from '../types';
import { CsvButton } from './CsvButton';
import { UserTimelineDrawer } from './UserTimelineDrawer';

/** The data class that lets a viewer see who dropped off, not only which workspaces (ADR-0009). */
export const PII_CLASS = 'dc:analytics.pii';

/** Whether the signed-in user holds `dc:analytics.pii`. */
export function useCanListUsers(): boolean {
  return (useCurrentUser().dataClasses ?? []).includes(PII_CLASS);
}

const TITLE = 'text-[19px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none';

/**
 * The drop-off lists of a funnel step (PA-FR-32), opened from a Steps row: the
 * workspaces whose deepest step was this one, for every member, and the people among them only
 * for a viewer with `dc:analytics.pii` (without it no user list is asked for or drawn).
 */
export function DropoffDrawer({
  query,
  step,
  user,
  userName,
  onUser,
  onClose,
}: {
  query: FunnelQuery;
  /** 1 to the number of steps minus one. */
  step: number;
  /** The user whose timeline is open in this drawer (`?user=`, PA-FR-51), if any. */
  user?: string | undefined;
  userName?: string | undefined;
  /** Opens a user's timeline (`undefined` goes back to the list). */
  onUser: (user: { id: string; name: string } | undefined) => void;
  onClose: () => void;
}) {
  const canListUsers = useCanListUsers();
  const label = query.steps[step - 1] ? stepLabel(query.steps[step - 1]?.event ?? '') : '';
  return (
    <Drawer
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      {user ? (
        <UserTimelineDrawer
          userId={user}
          name={userName}
          namespace={query.namespace ?? undefined}
          accountNames={new Map()}
          onBack={() => {
            onUser(undefined);
          }}
        />
      ) : (
        <DrawerContent aria-label={`Dropped off after ${label}`}>
          <div
            data-slot="drawer-header"
            className="flex items-center gap-2 border-b border-line px-4 py-3"
          >
            <span className="text-sm font-medium text-fg-3">Drop-off</span>
            <span className="flex-1" />
            <DrawerClose render={<Button variant="ghost" size="icon-sm" aria-label="Close" />}>
              <Icon icon={X} />
            </DrawerClose>
          </div>
          <DrawerBody>
            <DrawerTitle className={TITLE}>Dropped off after {label}</DrawerTitle>
            <UnitList
              query={query}
              step={step}
              unit="account"
              title="Workspaces"
              what="workspaces"
            />
            {canListUsers ? (
              <UnitList
                query={query}
                step={step}
                unit="user"
                title="Users"
                what="users"
                onUser={onUser}
              />
            ) : null}
          </DrawerBody>
        </DrawerContent>
      )}
    </Drawer>
  );
}

const withoutSplit = (query: FunnelQuery): FunnelQuery => {
  const copy = { ...query };
  Reflect.deleteProperty(copy, 'breakdown');
  return copy;
};

function UnitList({
  query,
  step,
  unit,
  title,
  what,
  onUser,
}: {
  query: FunnelQuery;
  step: number;
  unit: 'account' | 'user';
  title: string;
  what: string;
  onUser?: (user: { id: string; name: string }) => void;
}) {
  // The list is of the funnel entered by the viewer's unit; the split is left out, it is one list.
  const result = useQuery(
    adHocQuery({ ...withoutSplit(query), unit, dropoff: { step, limit: 100 } }),
  );
  const drop: Dropoff | null | undefined =
    result.data?.kind === 'funnel' ? result.data.dropoff : undefined;
  const units = drop?.units ?? [];
  return (
    <section aria-label={title} className="mt-4 grid gap-2">
      <div className="flex items-center gap-2">
        <h3 className="m-0 text-[13px] font-semibold">{title}</h3>
        <span className="flex-1" />
        <CsvButton
          name={['funnel-dropoff', what, `step-${String(step)}`]}
          header={[unit === 'account' ? 'Workspace' : 'User']}
          rows={units.map((u) => [u.name ?? u.unit])}
        />
      </div>
      {result.isPending ? (
        <p role="status" className="text-fg-3">
          Loading
        </p>
      ) : result.isError ? (
        <p role="alert" className="text-bad-ink">
          The list could not be loaded.
        </p>
      ) : units.length === 0 ? (
        <p className="text-fg-3">Nobody stopped here.</p>
      ) : (
        <>
          <p className="m-0 text-[12.5px] text-fg-3">
            {drop && drop.total > units.length
              ? `${String(units.length)} of ${drop.total.toLocaleString('en-US')} ${what}`
              : `${units.length.toLocaleString('en-US')} ${what}`}
          </p>
          <ul className="m-0 grid list-none gap-0 p-0 text-[12.5px]">
            {units.map((u) => (
              <li key={u.unit} className="border-b border-line py-1.5 last:border-b-0">
                {onUser && u.user_id ? (
                  <button
                    type="button"
                    aria-label={`Timeline of ${u.name ?? 'user'}`}
                    className="cursor-pointer text-left text-accent-ink hover:underline"
                    onClick={() => {
                      onUser({ id: u.user_id ?? '', name: u.name ?? '' });
                    }}
                  >
                    {u.name ?? 'User'}
                  </button>
                ) : (
                  (u.name ?? u.unit)
                )}
              </li>
            ))}
          </ul>
        </>
      )}
    </section>
  );
}
