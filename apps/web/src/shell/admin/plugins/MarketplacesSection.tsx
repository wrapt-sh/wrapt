import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, cn, Icon } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { formatDateTime } from '@/shell/settings/format';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { DataRow, Panel, Table } from '../system/shared';
import {
  AddMarketplaceDialog,
  RefreshMarketplaceDialog,
  RemoveMarketplaceDialog,
} from './AddMarketplaceDialog';
import { DailyCheck, useDailyCheck } from './DailyCheck';
import { InstallDrawer } from './InstallDrawer';
import { marketplaceErrorMessage, type MarketplaceErrorMessage } from './marketplace-errors';
import {
  hasInstalled,
  isWithdrawn,
  leftOut,
  offerOf,
  sourceLine,
  tierName,
  versionTagLabel,
} from './marketplace-model';
import {
  CheckNote,
  Eyebrow,
  Note,
  RefusalNote,
  Step,
  TAG,
  TrustChip,
  UnavailableNote,
} from './marketplace-ui';
import {
  marketplacePendingBuildsQuery,
  marketplacePluginsQuery,
  marketplacesQuery,
  refreshAfterMarketplaceChange,
  refreshMarketplace,
  removeMarketplace,
  type MarketplacePlugin,
  type MarketplaceView,
  type PendingBuild,
} from './marketplaces-api';
import { PluginTabs, type PluginsTab } from './PluginTabs';

const COLUMNS = ['Marketplace', 'Trust', 'Plugins', 'Last check', ''];
const PLUGIN_COLUMNS = [
  'Plugin',
  'Kind / tier',
  'License',
  'Publisher',
  'Latest',
  'Installed',
  'Versions',
  '',
];

/** One plugin of one marketplace, whose install or update is reviewed. */
export interface PluginToReview {
  marketplace: string;
  plugin: string;
}

/**
 * Reads the official marketplace once by itself, so that nobody has to find Refresh on the first
 * day. Not when the daily check is off: then the server contacts nobody without being asked.
 */
function useFirstRead(list: readonly MarketplaceView[]): string | null {
  const { api } = useShellServices();
  const allowed = useDailyCheck();
  const write = useWriteState();
  const asked = useRef(false);
  const unread = list.find(
    (m) => m.trust === 'first-party' && !m.unavailable && !m.refreshed_at && !m.last_check,
  )?.id;
  const { mutate, isPending } = useMutation({
    mutationFn: guardedMutationFn((input: { id: string; key: string }) =>
      refreshMarketplace(api, input.id, {}, input.key),
    ),
    // A failure is in the list too, with its reason.
    onSettled: () => {
      refreshAfterMarketplaceChange(api);
    },
  });
  const go = unread !== undefined && allowed === true && !write.disabled;
  useEffect(() => {
    if (!go || asked.current) return;
    asked.current = true;
    mutate({ id: unread, key: newIdempotencyKey() });
  }, [go, unread, mutate]);
  return isPending ? (unread ?? null) : null;
}

/** When a marketplace was read the last time, and how old its list is when that did not work. */
function LastCheck({ marketplace, reading }: { marketplace: MarketplaceView; reading: boolean }) {
  const { last_check: check, refreshed_at: from, unavailable } = marketplace;
  if (reading) return <span className="text-fg-3">Reading…</span>;
  if (check?.problem)
    return (
      <>
        <span className="text-warn-ink">Last check failed</span>
        <div className="text-sm text-fg-3">
          {from ? `List from ${formatDateTime(from)}` : 'No list yet'}
        </div>
      </>
    );
  const at = check?.at ?? from;
  if (at) return formatDateTime(at);
  return <span className="text-fg-3">{unavailable ? 'Not in use' : 'Not read yet'}</span>;
}

/**
 * The Marketplaces tab of Admin > Plugins (PL3b, ADR-0115): the added marketplaces with their
 * trust, Add, Refresh and Remove, and the plugins one lists with Install and Upgrade. The reads run
 * only while this tab is open.
 */
export function MarketplacesPanel({
  tab,
  onTab,
  installedCount,
  updates,
  review,
}: {
  tab: PluginsTab;
  onTab: (tab: PluginsTab) => void;
  installedCount: number;
  /** How many installed plugins have a newer version. */
  updates: number;
  /** The update to review at once, when the person comes from an installed plugin. */
  review: PluginToReview | null;
}) {
  const { api } = useShellServices();
  const query = useQuery(marketplacesQuery(api));
  const stepUp = useStepUp();
  const write = useWriteState();
  const [selected, setSelected] = useState(review?.marketplace ?? null);
  const [adding, setAdding] = useState(false);
  const [refreshing, setRefreshing] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const [installing, setInstalling] = useState(review);
  const [note, setNote] = useState<MarketplaceErrorMessage | null>(null);

  const items = query.data?.items;
  const list = items ?? [];
  const reading = useFirstRead(list);
  const sel = list.find((m) => m.id === selected);
  const refreshTarget = list.find((m) => m.id === refreshing);
  const removeTarget = list.find((m) => m.id === removing);

  const removal = useMutation({
    mutationFn: guardedMutationFn((input: { id: string; key: string }) =>
      removeMarketplace(api, input.id, input.key),
    ),
    onSettled: () => {
      refreshAfterMarketplaceChange(api);
    },
  });
  const remove = (m: MarketplaceView) => {
    removal.mutate(
      { id: m.id, key: newIdempotencyKey() },
      {
        onSuccess: () => {
          stepUp.dismiss();
          setRemoving(null);
          setNote(null);
          if (selected === m.id) setSelected(null);
          notify({ title: 'Marketplace removed' });
        },
        onError: (error) => {
          setRemoving(null);
          if (stepUp.handle(error)) return;
          setNote(marketplaceErrorMessage(error, 'remove the marketplace'));
        },
      },
    );
  };

  const tools: ReactNode = (
    <>
      <span className="text-sm text-fg-3">
        {list.length === 1 ? '1 marketplace' : `${String(list.length)} marketplaces`}
      </span>
      <Button
        variant="primary"
        size="sm"
        disabled={write.disabled}
        onClick={() => {
          setNote(null);
          setAdding(true);
        }}
      >
        <Icon icon={Plus} size={14} />
        Add marketplace
      </Button>
    </>
  );

  return (
    <>
      <Panel title="Marketplaces" tools={tools}>
        <PluginTabs
          tab={tab}
          onTab={onTab}
          installed={installedCount}
          updates={updates}
          {...(items === undefined ? {} : { marketplaces: items.length })}
        />
        {stepUp.prompt && <div className="px-3.5 pt-3">{stepUp.prompt}</div>}
        {note && (
          <div className="px-3.5 pt-3">
            <RefusalNote error={note} />
          </div>
        )}
        {query.isPending && <LoadingState label="Loading marketplaces" />}
        {query.isError && (
          <ErrorState
            title="Couldn't load marketplaces"
            onRetry={() => {
              void query.refetch();
            }}
          />
        )}
        {items && (
          <Table label="Marketplaces" columns={COLUMNS}>
            {items.map((m) => (
              <DataRow
                key={m.id}
                onOpen={() => {
                  setNote(null);
                  setSelected(m.id);
                }}
              >
                <td>
                  <div className="font-medium">{m.name}</div>
                  <div className="font-mono text-sm break-words text-fg-2">{sourceLine(m)}</div>
                </td>
                <td>
                  <TrustChip marketplace={m} />
                </td>
                <td className="font-mono">
                  {m.refreshed_at ? m.plugin_count : <span className="text-fg-3">—</span>}
                </td>
                <td>
                  <LastCheck marketplace={m} reading={reading === m.id} />
                </td>
                <td>
                  {!m.unavailable && (
                    <div className="flex justify-end gap-1.5">
                      <Button
                        size="sm"
                        disabled={write.disabled}
                        onClick={() => {
                          setNote(null);
                          setRefreshing(m.id);
                        }}
                      >
                        Refresh
                      </Button>
                      {m.trust !== 'first-party' && (
                        <Button
                          size="sm"
                          disabled={write.disabled}
                          onClick={() => {
                            setNote(null);
                            setRemoving(m.id);
                          }}
                        >
                          Remove
                        </Button>
                      )}
                    </div>
                  )}
                </td>
              </DataRow>
            ))}
          </Table>
        )}
        {list.map(
          (m) =>
            m.unavailable &&
            m !== sel && (
              <div key={m.id} className="p-3.5">
                <UnavailableNote why={m.unavailable} />
              </div>
            ),
        )}
        {list.some((m) => !m.unavailable) && <DailyCheck />}
      </Panel>
      {sel ? (
        <MarketplaceDetail
          marketplace={sel}
          onBack={() => {
            setSelected(null);
          }}
          onInstall={(plugin) => {
            setInstalling({ marketplace: sel.id, plugin: plugin.id });
          }}
        />
      ) : (
        list.some((m) => !m.unavailable) && (
          <Note>
            Choose a marketplace to see its plugins. Nothing is installed without you reviewing its
            permissions.
          </Note>
        )
      )}
      {adding && (
        <AddMarketplaceDialog
          onClose={() => {
            setAdding(false);
          }}
        />
      )}
      {refreshTarget && (
        <RefreshMarketplaceDialog
          marketplace={refreshTarget}
          onClose={() => {
            setRefreshing(null);
          }}
        />
      )}
      {removeTarget && (
        <RemoveMarketplaceDialog
          marketplace={removeTarget}
          busy={removal.isPending}
          onConfirm={() => {
            remove(removeTarget);
          }}
          onClose={() => {
            setRemoving(null);
          }}
        />
      )}
      {installing && (
        <InstallDrawerHost
          marketplaces={list}
          target={installing}
          onClose={() => {
            setInstalling(null);
          }}
        />
      )}
    </>
  );
}

/** Finds the opened plugin in the marketplace's catalog (the drawer needs its versions). */
function InstallDrawerHost({
  marketplaces,
  target,
  onClose,
}: {
  marketplaces: readonly MarketplaceView[];
  target: PluginToReview;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const catalog = useQuery(marketplacePluginsQuery(api, target.marketplace));
  const marketplace = marketplaces.find((m) => m.id === target.marketplace);
  const plugin = catalog.data?.items.find((p) => p.id === target.plugin);
  if (!marketplace || !plugin) return null;
  return <InstallDrawer marketplace={marketplace} plugin={plugin} onClose={onClose} />;
}

function Installed({
  plugin,
  requested,
  known,
}: {
  plugin: MarketplacePlugin;
  /** The pending builds were read; until then "Not installed" would be a guess. */
  known: boolean;
  /** A build request of this plugin waits for an admin. */
  requested: boolean;
}) {
  if (plugin.taken_by === 'first-party')
    return <span className="text-fg-3">Part of this build</span>;
  if (plugin.taken_by) return <span className="text-fg-3">Installed from {plugin.taken_by}</span>;
  if (hasInstalled(plugin))
    return (
      <>
        <span className="font-mono">{plugin.installed_version}</span>
        {isWithdrawn(plugin) && (
          <div className="text-sm text-warn-ink">
            The publisher withdrew {plugin.installed_version}
          </div>
        )}
      </>
    );
  if (requested) return <span className="text-warn-ink">Build requested</span>;
  return <span className="text-fg-3">{known ? 'Not installed' : '—'}</span>;
}

/** The mockup's `.mkt-pend`: native installs recorded and waiting for an admin build. */
function PendingBuilds({ builds }: { builds: readonly PendingBuild[] }) {
  return (
    <section
      aria-label="Waiting for an admin build"
      className="flex flex-col gap-1.5 px-3.5 pt-3 pb-3.5"
    >
      <Eyebrow>Waiting for an admin build</Eyebrow>
      {builds.map((b) => (
        <div
          key={`${b.plugin_id}:${b.version}`}
          className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-md"
        >
          <span className="min-w-0 flex-1">
            <b>{b.name}</b> <span className="font-mono">{b.version}</span>
            <span className="text-sm text-fg-3">
              {` · ${b.plugin_id} · requested ${formatDateTime(b.requested_at)}`}
            </span>
            <details className="mt-1 text-sm">
              <summary className="cursor-pointer text-fg-2">Build steps</summary>
              <ol className="mt-1.5 flex list-decimal flex-col gap-1 pl-5">
                {b.instructions.map((step) => (
                  <Step key={step} text={step} />
                ))}
              </ol>
            </details>
          </span>
        </div>
      ))}
    </section>
  );
}

function PluginAction({ plugin, onInstall }: { plugin: MarketplacePlugin; onInstall: () => void }) {
  const offer = offerOf(plugin);
  switch (offer.kind) {
    case 'taken':
    case 'none':
      return null;
    case 'current':
      return <span className="text-fg-3">Up to date</span>;
    case 'choose':
      return (
        <div className="flex flex-col items-start gap-1">
          <span className="text-sm text-fg-3">
            {plugin.latest_version ? 'Newer test versions' : 'Only test versions so far'}
          </span>
          <Button size="sm" onClick={onInstall}>
            Choose a version
          </Button>
        </div>
      );
    case 'update':
    case 'install':
      return (
        <Button size="sm" variant="primary" onClick={onInstall}>
          {offer.kind === 'update' ? `Update to ${offer.version}` : 'Install'}
        </Button>
      );
  }
}

/** One marketplace: its stored index's plugins with their versions and what is installed. */
function MarketplaceDetail({
  marketplace,
  onBack,
  onInstall,
}: {
  marketplace: MarketplaceView;
  onBack: () => void;
  onInstall: (plugin: MarketplacePlugin) => void;
}) {
  const { api } = useShellServices();
  const used = !marketplace.unavailable;
  const query = useQuery({ ...marketplacePluginsQuery(api, marketplace.id), enabled: used });
  const pendingQuery = useQuery({
    ...marketplacePendingBuildsQuery(api, marketplace.id),
    enabled: used,
  });
  const pending = pendingQuery.data?.items ?? [];
  const plugins = query.data?.items ?? [];
  const missing = leftOut(query.data?.left_out ?? []);
  const read = used && marketplace.refreshed_at != null;
  const meta = [
    read ? `${String(plugins.length)} plugins` : null,
    marketplace.serial ? `list ${String(marketplace.serial)}` : null,
    marketplace.index_commit ? `index at ${marketplace.index_commit.slice(0, 7)}` : null,
    marketplace.owner?.name ?? null,
  ].filter((part): part is string => part !== null);
  return (
    <section
      aria-label={`${marketplace.name} marketplace`}
      className="min-w-0 overflow-hidden rounded-md border border-line bg-surface"
    >
      <div className="flex flex-wrap items-center gap-2 border-b border-line px-3.5 py-2.5">
        <Button variant="ghost" size="sm" onClick={onBack}>
          <span aria-hidden="true">←</span>
          All marketplaces
        </Button>
        <h3 className="text-md font-semibold">{marketplace.name}</h3>
        <TrustChip marketplace={marketplace} />
        <span className="grow" />
        <span className="text-sm text-fg-3">{meta.join(' · ')}</span>
      </div>
      {marketplace.unavailable && (
        <div className="p-3.5">
          <UnavailableNote why={marketplace.unavailable} />
        </div>
      )}
      {used && (marketplace.last_check?.problem ?? !read) && (
        <div className="p-3.5">
          <CheckNote marketplace={marketplace} />
        </div>
      )}
      {used && pendingQuery.isPending && <LoadingState label="Loading pending builds" />}
      {pendingQuery.isError && (
        <ErrorState
          title="Couldn't load pending builds"
          onRetry={() => {
            void pendingQuery.refetch();
          }}
        />
      )}
      {pending.length > 0 && <PendingBuilds builds={pending} />}
      {used && query.isPending && <LoadingState label="Loading plugins" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load the plugins"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {read && query.data && (
        <Table label={`Plugins of ${marketplace.name}`} columns={PLUGIN_COLUMNS}>
          {plugins.map((p) => (
            <tr key={p.id}>
              <td>
                <div className="font-medium">{p.name}</div>
                <div className="font-mono text-2xs text-fg-3">{p.id}</div>
                {p.description && (
                  <div className="max-w-[280px] text-sm text-fg-2">{p.description}</div>
                )}
              </td>
              <td>
                {p.kind}
                <span className="text-fg-3"> · {tierName(p.tier)}</span>
              </td>
              <td>{p.license}</td>
              <td>{p.publisher ?? '—'}</td>
              <td className="font-mono">
                {p.latest_version ?? <span className="text-fg-3">None</span>}
              </td>
              <td>
                <Installed
                  plugin={p}
                  known={pendingQuery.isSuccess}
                  requested={pending.some((b) => b.plugin_id === p.id)}
                />
              </td>
              <td>
                <span className="flex flex-wrap gap-1.25">
                  {p.versions.map((v) => (
                    <span
                      key={v.version}
                      className={cn(
                        TAG,
                        'font-mono text-2xs',
                        v.yanked && 'text-fg-3 line-through',
                        !v.yanked && !v.compatible && 'text-bad-ink',
                      )}
                    >
                      {versionTagLabel(v)}
                    </span>
                  ))}
                </span>
                {missing.versions(p.id).map((v) => (
                  <div key={v} className="mt-1 text-sm text-fg-3">
                    {v} needs a newer Wrapt
                  </div>
                ))}
              </td>
              <td>
                <PluginAction
                  plugin={p}
                  onInstall={() => {
                    onInstall(p);
                  }}
                />
              </td>
            </tr>
          ))}
        </Table>
      )}
      {read && missing.plugins.length > 0 && (
        <p className="p-3.5 text-md text-fg-3">
          Not shown, because they need a newer Wrapt:{' '}
          <span className="font-mono">{missing.plugins.join(', ')}</span>
        </p>
      )}
    </section>
  );
}
