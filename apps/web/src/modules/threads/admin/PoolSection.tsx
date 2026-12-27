import {
  Button,
  Icon,
  Menu,
  MenuContent,
  MenuItem,
  MenuTrigger,
  Meter,
  Pill,
  type PillVariant,
} from '@wrapt/ui';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { MoreHorizontal, Plus } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { EntityChip, guardedMutationFn, notify, ViewBarSlot } from '@/shell/sdk';
import { errorDetail } from '../errors';
import { bucketStatusLabel, clockTime, windowText } from '../format';
import { bucketAction, type BucketVerb } from '../requests';
import type { PoolBucket } from '../types';
import { chipState } from '../context/Section';
import { refreshThreads } from '../context/write';
import type { PoolDialog } from './dialog-types';
import { AdminPanel, TH } from './Frame';
import { WhoPaysCard } from './WhoPaysCard';
import { acceptancesQuery } from './queries';
import { usePoolBuckets } from './use-pool';

const Dialogs = lazy(() => import('./PoolDialogs').then((m) => ({ default: m.PoolDialogHost })));

const TONE: Record<PoolBucket['status'], PillVariant> = {
  ok: 'neutral',
  cooling: 'idle',
  unhealthy: 'neutral',
  disabled: 'done',
  draining: 'idle',
};

function StatusPill({ bucket }: { bucket: PoolBucket }) {
  // An account without a live credential is unfinished, whatever its status says (D16.4).
  if (bucket.credential == null) return <Pill variant="idle">No credential</Pill>;
  const label = bucketStatusLabel(bucket);
  if (bucket.status === 'ok') {
    return bucket.in_use > 0 ? (
      <Pill variant="run">{label}</Pill>
    ) : (
      <Pill variant="neutral">
        <span aria-hidden="true" className="size-1.5 rounded-full bg-good" />
        {label}
      </Pill>
    );
  }
  if (bucket.status === 'unhealthy') {
    return (
      <Pill variant={TONE[bucket.status]} className="text-bad-ink">
        <span aria-hidden="true" className="size-1.5 rounded-full bg-bad" />
        {label}
      </Pill>
    );
  }
  return <Pill variant={TONE[bucket.status]}>{label}</Pill>;
}

/** An API-key account is billed per use and has no plan windows (mockup `usage`, OS5c-1). */
const isApiKey = (bucket: PoolBucket): boolean =>
  bucket.provider === 'anthropic_api' || bucket.provider === 'openai_api';

function Usage({ label, value }: { label: string; value: number | null | undefined }) {
  const pct = value ?? null;
  return (
    <div className="flex items-center gap-2">
      <Meter value={pct} label={label} className="min-w-15 flex-1" />
      <span className="w-8.5 text-right font-mono text-2xs text-fg-3">{windowText(pct)}</span>
    </div>
  );
}

function UsedBy({ bucket }: { bucket: PoolBucket }) {
  const holders = bucket.holders ?? [];
  if (holders.length > 0) {
    return (
      <span className="flex max-w-44 flex-col items-start gap-1">
        {holders.map((h) => (
          <EntityChip
            key={h.ref}
            refId={h.ref}
            {...(h.title ? { title: h.title } : {})}
            state={chipState(h.state)}
          />
        ))}
      </span>
    );
  }
  if (bucket.in_use > 0) {
    return (
      <span className="text-fg-2">{`${String(bucket.in_use)} of ${String(bucket.slots)} slots in use`}</span>
    );
  }
  return <span className="text-fg-3">–</span>;
}

/** The outcome of a check as a toast (D16.1): when it ran, and why it failed. */
function checkNotice(bucket: PoolBucket) {
  const at = clockTime(bucket.last_checked_at ?? new Date().toISOString());
  const failed = bucket.status === 'unhealthy' || (bucket.last_error ?? '') !== '';
  return {
    title: failed
      ? `Check failed for ${bucket.label} at ${at}${bucket.last_error ? `: ${bucket.last_error}` : ''}`
      : `Checked ${bucket.label}: OK at ${at}`,
  };
}

function RowMenu({
  bucket,
  open,
  onEnabled,
}: {
  bucket: PoolBucket;
  open: (dialog: PoolDialog) => void;
  /** After *Enable* turned a pooled account on: the section asks for the acceptance if none exists. */
  onEnabled: () => void;
}) {
  const run = useMutation<PoolBucket, Error, BucketVerb>({
    mutationFn: guardedMutationFn((verb: BucketVerb) =>
      bucketAction(bucket.id, verb, newIdempotencyKey()),
    ),
    // A refused action is reported at once; the person retries.
    retry: false,
    onSuccess: (updated, verb) => {
      refreshThreads();
      if (verb === 'check') notify(checkNotice(updated));
      if (verb === 'enable' && updated.sharing === 'pooled') onEnabled();
    },
    onError: (error) => {
      notify({
        title: `Could not update ${bucket.label}`,
        description: errorDetail(error, 'Try again.'),
      });
    },
  });
  const enabled = bucket.status !== 'disabled';
  return (
    <Menu>
      <MenuTrigger
        render={
          <Button variant="ghost" size="icon-sm" aria-label={`Actions for ${bucket.label}`} />
        }
      >
        <Icon icon={MoreHorizontal} />
      </MenuTrigger>
      <MenuContent align="end">
        <MenuItem
          onClick={() => {
            open({ kind: 'credential', bucket });
          }}
        >
          Set credential
        </MenuItem>
        <MenuItem
          onClick={() => {
            open({ kind: 'edit', bucket });
          }}
        >
          Edit details
        </MenuItem>
        <MenuItem
          onClick={() => {
            open({ kind: 'slots', bucket });
          }}
        >
          Edit slots
        </MenuItem>
        {enabled ? (
          <MenuItem
            onClick={() => {
              run.mutate('disable');
            }}
          >
            Disable
          </MenuItem>
        ) : (
          <MenuItem
            onClick={() => {
              run.mutate('enable');
            }}
          >
            Enable
          </MenuItem>
        )}
        {bucket.status !== 'draining' && enabled ? (
          <MenuItem
            onClick={() => {
              run.mutate('drain');
            }}
          >
            Drain
          </MenuItem>
        ) : null}
        <MenuItem
          onClick={() => {
            run.mutate('check');
          }}
        >
          Check now
        </MenuItem>
        <MenuItem
          onClick={() => {
            open({ kind: 'remove', bucket });
          }}
        >
          Remove
        </MenuItem>
      </MenuContent>
    </Menu>
  );
}

const plural = (n: number, one: string, many: string): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/**
 * Admin > Account pool (D11, mockup `poolBody`; moved from the Threads tab): the shared accounts
 * with their status, holders and limits. *Add account* is in the view bar. The acceptance of
 * pooled logins is asked for where it is needed (D16.3): after adding or enabling a pooled
 * account when none is recorded, from the banner and from `?accept=1`.
 */
export function PoolSection() {
  const client = useQueryClient();
  const router = useRouter();
  const search = useRouterState({ select: (s) => s.location.search }) as Record<string, unknown>;
  const acceptFromUrl = String(search['accept']) === '1';
  const buckets = usePoolBuckets();
  const acceptances = useQuery(acceptancesQuery());
  const [chosen, setDialog] = useState<PoolDialog | null>(null);
  const dialog: PoolDialog | null = chosen ?? (acceptFromUrl ? { kind: 'accept' } : null);
  const rows = buckets.data ?? [];
  const free = rows.filter((b) => b.status === 'ok' && b.in_use === 0).length;
  const busy = rows.filter((b) => b.in_use > 0).length;
  const cooling = rows.filter((b) => b.status === 'cooling').length;
  const pooled = rows.filter((b) => b.sharing === 'pooled').length;
  const waiting = pooled > 0 && acceptances.data?.length === 0;

  /** A pooled account was added or enabled: ask for the acceptance when none is recorded. */
  const askForAcceptance = () => {
    void client
      .query({ ...acceptancesQuery(), staleTime: 0 })
      .then((list) => {
        if (list.length === 0) setDialog({ kind: 'accept' });
      })
      .catch(() => undefined);
  };
  const close = () => {
    setDialog(null);
    if (acceptFromUrl)
      void router.navigate({
        to: '.',
        search: (previous: Record<string, unknown>) => {
          return Object.fromEntries(Object.entries(previous).filter(([key]) => key !== 'accept'));
        },
        replace: true,
        resetScroll: false,
      } as never);
  };
  return (
    <>
      <ViewBarSlot placement="end">
        <Button
          size="sm"
          variant="primary"
          onClick={() => {
            setDialog({ kind: 'add' });
          }}
        >
          <Icon icon={Plus} />
          Add account
        </Button>
      </ViewBarSlot>
      <div className="mb-3">
        <WhoPaysCard />
      </div>
      <AdminPanel
        title="Account pool"
        aside={
          <>
            <span className="text-sm text-fg-3">{`${String(free)} free · ${String(busy)} in use · ${String(cooling)} cooling down`}</span>
            <Menu>
              <MenuTrigger
                render={<Button variant="ghost" size="icon-sm" aria-label="More pool actions" />}
              >
                <Icon icon={MoreHorizontal} />
              </MenuTrigger>
              <MenuContent align="end">
                <MenuItem
                  onClick={() => {
                    setDialog({ kind: 'accept' });
                  }}
                >
                  Record pooled-login acceptance
                </MenuItem>
              </MenuContent>
            </Menu>
          </>
        }
      >
        {waiting ? (
          <div
            role="status"
            className="mx-3.5 mb-2.5 flex flex-wrap items-center gap-2 rounded-md bg-sunken px-3 py-2 text-md shadow-[inset_0_0_0_1px_var(--line-2)]"
          >
            <span>
              {`${plural(pooled, 'pooled account is', 'pooled accounts are')} waiting for shared-login acceptance`}
            </span>
            <span aria-hidden="true" className="text-fg-3">
              ·
            </span>
            <Button
              size="sm"
              onClick={() => {
                setDialog({ kind: 'accept' });
              }}
            >
              Review
            </Button>
          </div>
        ) : null}
        {buckets.isPending ? (
          <p className="px-3.5 py-3 text-md text-fg-3">Loading accounts…</p>
        ) : null}
        {buckets.isError ? (
          <p className="px-3.5 py-3 text-md text-fg-2">Could not load the accounts.</p>
        ) : null}
        {buckets.data ? (
          <div className="overflow-x-auto px-3.5 pb-3.5">
            <table className="w-full border-collapse text-md">
              <thead>
                <tr className="border-b border-line text-left text-[11.5px] text-fg-3">
                  <th className={TH}>Account</th>
                  <th className={TH}>Account email</th>
                  <th className={TH}>Plan</th>
                  <th className={TH}>Status</th>
                  <th className={TH}>Used by</th>
                  <th className={`min-w-32.5 ${TH}`}>5-hour window</th>
                  <th className={`min-w-32.5 ${TH}`}>Weekly limit</th>
                  <th className="px-2.5 py-1.5">
                    <span className="sr-only">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {rows.map((bucket) => (
                  <tr key={bucket.id} className="border-b border-line align-middle last:border-b-0">
                    <td className="px-2.5 py-2 font-mono text-xs whitespace-nowrap">
                      {bucket.label}
                    </td>
                    <td className="px-2.5 py-2 font-mono text-xs whitespace-nowrap text-fg-3">
                      {bucket.account_email ?? '–'}
                    </td>
                    <td className="px-2.5 py-2 whitespace-nowrap">
                      {bucket.plan}
                      {bucket.sharing === 'pooled' ? (
                        <Pill
                          variant="neutral"
                          title="Shared login — owner-accepted risk"
                          className="ml-1.5 h-4 px-1.5 text-2xs whitespace-nowrap"
                        >
                          Shared login
                        </Pill>
                      ) : null}
                    </td>
                    <td className="px-2.5 py-2">
                      <span className="flex flex-wrap items-center gap-1.5">
                        <StatusPill bucket={bucket} />
                        {bucket.credential == null ? (
                          <Button
                            size="sm"
                            onClick={() => {
                              setDialog({ kind: 'credential', bucket });
                            }}
                          >
                            Set credential
                          </Button>
                        ) : null}
                      </span>
                      {bucket.last_error ? (
                        <span className="mt-1 block text-sm text-bad-ink">{bucket.last_error}</span>
                      ) : null}
                      {bucket.last_checked_at ? (
                        <span
                          title={new Date(bucket.last_checked_at).toLocaleString()}
                          className="mt-0.5 block text-2xs text-fg-3"
                        >
                          {`Last checked ${clockTime(bucket.last_checked_at)}`}
                        </span>
                      ) : null}
                    </td>
                    <td className="px-2.5 py-2">
                      <UsedBy bucket={bucket} />
                    </td>
                    {isApiKey(bucket) ? (
                      <>
                        <td className="px-2.5 py-2 text-fg-3">–</td>
                        <td className="px-2.5 py-2 text-fg-3">–</td>
                      </>
                    ) : (
                      <>
                        <td className="px-2.5 py-2">
                          <Usage
                            label={`${bucket.label} 5-hour window`}
                            value={bucket.five_hour_pct}
                          />
                        </td>
                        <td className="px-2.5 py-2">
                          <Usage label={`${bucket.label} weekly limit`} value={bucket.weekly_pct} />
                        </td>
                      </>
                    )}
                    <td className="px-2.5 py-2">
                      <RowMenu bucket={bucket} open={setDialog} onEnabled={askForAcceptance} />
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
      </AdminPanel>
      {dialog ? (
        <Suspense fallback={null}>
          <Dialogs dialog={dialog} onClose={close} onPooledAdded={askForAcceptance} />
        </Suspense>
      ) : null}
    </>
  );
}
