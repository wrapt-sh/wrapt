import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Pill, SegmentedControl } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useMemo, useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { pluginAvailabilityQuery } from '@/shell/plugins/queries';
import { useShellServices } from '@/shell/services';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { DataRow, Panel, Table } from '../system/shared';
import { pluginsQuery, postPlugin, type PluginCascadeBody, type PluginEnableBody } from './api';
import {
  enabledDependents,
  missingRequirements,
  restoreCandidates,
  usesWhenInstalled,
} from './chain';
import { ChainDialog, NeedsDialog, type ListedPlugin } from './ChainDialog';
import { ConfirmDialog } from './ConfirmDialog';
import { changedList, pluginErrorMessage, type PluginErrorMessage } from './errors';
import {
  modulesProvided,
  sortPlugins,
  stateLabel,
  type PluginAction,
  type PluginRow,
  type PluginState,
} from './model';
import { MarketplacesPanel, type PluginToReview } from './MarketplacesSection';
import { PluginDrawer, StateBadge } from './PluginDrawer';
import { PluginTabs, type PluginsTab } from './PluginTabs';
import { tierName } from './marketplace-model';
import { PurgeCounts } from './PurgeCounts';
import { PurgeDialog } from './PurgeDialog';
import { RestoreDialog } from './RestoreDialog';

type Filter = 'all' | PluginState;
const FILTERS: readonly Filter[] = ['all', 'enabled', 'disabled', 'maintenance', 'purged'];
const COLUMNS = ['Plugin', 'Version', 'Kind / tier', 'State', 'Core / removable', 'Provides'];

type Change =
  | { action: 'enable'; id: string; key: string; body?: PluginEnableBody }
  | { action: 'disable' | 'remove'; id: string; key: string; body?: PluginCascadeBody }
  | { action: 'purge'; id: string; key: string; confirm: string };

/**
 * What the person is being asked. A foundation's chain, a plugin's requirements and the plugins to
 * bring back carry the list that was shown (`ids`): it is what the request sends, so the server can
 * tell when it has moved. `round` changes with the list, so a dialog asks again.
 */
type Asking =
  | { kind: 'confirm'; action: 'disable' | 'remove'; id: string }
  | {
      kind: 'chain';
      action: 'disable' | 'remove';
      id: string;
      ids: string[];
      notice: string | null;
      round: number;
    }
  | { kind: 'needs' | 'restore'; id: string; ids: string[]; notice: string | null; round: number };

const DONE: Record<PluginAction, (name: string) => string> = {
  enable: (name) => `${name} is enabled`,
  disable: (name) => `${name} is switched off. Its data is kept.`,
  remove: (name) => `${name} is in maintenance. Purge deletes its data later.`,
  purge: (name) => `${name} purged. Its data is deleted.`,
};

/** The toast after a change; a chain or a restore says how many plugins went with it. */
function doneText(plugin: PluginRow, change: Change): string {
  const plural = (n: number) => `${String(n)} plugin${n === 1 ? '' : 's'}`;
  if (change.action === 'purge') return DONE.purge(plugin.name);
  if (change.action === 'enable') {
    const n = change.body?.restore?.length ?? 0;
    return n > 0
      ? `${plugin.name} is enabled, with ${plural(n)} switched back on`
      : DONE.enable(plugin.name);
  }
  const n = change.body?.cascade.expected.length ?? 0;
  if (n === 0) return DONE[change.action](plugin.name);
  return change.action === 'remove'
    ? `${plugin.name} is in maintenance and ${plural(n)} ${n === 1 ? 'is' : 'are'} switched off. Their data is kept.`
    : `${plugin.name} and ${plural(n)} ${n === 1 ? 'is' : 'are'} switched off. Their data is kept.`;
}

/**
 * Admin → Plugins (PL3a, ADR-0115): every installed plugin with its state, a drawer with what it
 * needs and what needs it, and Enable, Disable, Remove and Purge. Admin only; a change is not
 * optimistic: the buttons are off while it runs and both the list and the install state the rail,
 * tabs and search follow are read again when it settles, even when it was refused.
 */
export function PluginsSection() {
  const { user } = useShellServices();
  if (user.role !== 'admin') return null;
  return <PluginsPanel />;
}

function PluginsPanel() {
  const { api, registry, pluginProblems, pluginRefusals } = useShellServices();
  const query = useQuery(pluginsQuery(api));
  const stepUp = useStepUp();
  const write = useWriteState();
  const [tab, setTab] = useState<PluginsTab>('installed');
  const [filter, setFilter] = useState<Filter>('all');
  const [openId, setOpenId] = useState<string | null>(null);
  /** The update that was chosen at an installed plugin; the Marketplaces tab opens its review. */
  const [updating, setUpdating] = useState<PluginToReview | null>(null);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [purging, setPurging] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<{ id: string; message: PluginErrorMessage } | null>(null);

  const mutation = useMutation({
    mutationFn: guardedMutationFn((change: Change) =>
      change.action === 'purge'
        ? postPlugin(api, 'purge', change.id, change.key, { confirm: change.confirm })
        : change.action === 'enable'
          ? postPlugin(api, 'enable', change.id, change.key, change.body)
          : postPlugin(api, change.action, change.id, change.key, change.body),
    ),
    // Settled, not success: a refusal after another admin changed the state, or a lost answer,
    // leaves both reads stale. Through the read epochs, so a read already in flight cannot put
    // the old state back.
    onSettled: () => {
      void invalidateQueries({ queryKey: pluginsQuery(api).queryKey });
      void invalidateQueries({ queryKey: pluginAvailabilityQuery(api).queryKey });
    },
  });

  const all = useMemo(() => sortPlugins(query.data?.items ?? []), [query.data]);
  const names = useMemo(() => new Map(all.map((p) => [p.id, p.name])), [all]);
  const count = (f: Filter) => (f === 'all' ? all.length : all.filter((p) => p.state === f).length);
  const rows = all.filter((p) => filter === 'all' || p.state === filter);
  const open = all.find((p) => p.id === openId);
  const purgeTarget = all.find((p) => p.id === purging);
  const asked = all.find((p) => p.id === asking?.id);

  // The purge may have gone through while its answer was lost: once the refreshed list shows the
  // plugin purged, the dialog has nothing left to ask. It is derived closed, not closed by an effect.
  const purgeOpen = purgeTarget?.state === 'purged' ? undefined : purgeTarget;

  const run = (plugin: PluginRow, change: Change) => {
    mutation.mutate(change, {
      onSuccess: () => {
        stepUp.dismiss();
        setRefusal(null);
        setAsking(null);
        setPurging(null);
        notify({ title: doneText(plugin, change) });
      },
      onError: (error) => {
        // The list the person confirmed has moved: nothing changed. Show the new one and ask again.
        const changed = changedList(error);
        if (
          changed &&
          asking &&
          asking.kind !== 'confirm' &&
          asking.id === plugin.id &&
          (changed.code === 'plugin_dependents_changed') === (asking.kind === 'chain')
        ) {
          const notice = pluginErrorMessage(error, change.action, plugin, names).detail;
          setAsking({ ...asking, ids: changed.ids, notice, round: asking.round + 1 });
          return;
        }
        setAsking(null);
        if (stepUp.handle(error)) return;
        setRefusal({
          id: plugin.id,
          message: pluginErrorMessage(error, change.action, plugin, names),
        });
      },
    });
  };
  const start = (plugin: PluginRow, action: PluginAction) => {
    setRefusal(null);
    stepUp.dismiss();
    if (action === 'purge') setPurging(plugin.id);
    else if (action === 'enable') {
      const needed = missingRequirements(plugin, all).missing.map((p) => p.id);
      if (plugin.foundation === true && restoreCandidates(plugin, all).length > 0) {
        setAsking({ kind: 'restore', id: plugin.id, ids: needed, notice: null, round: 0 });
      } else if (needed.length > 0) {
        setAsking({ kind: 'needs', id: plugin.id, ids: needed, notice: null, round: 0 });
      } else run(plugin, { action, id: plugin.id, key: newIdempotencyKey() });
    } else {
      const stops = plugin.foundation === true ? enabledDependents(plugin, all) : [];
      setAsking(
        stops.length > 0
          ? {
              kind: 'chain',
              action,
              id: plugin.id,
              ids: stops.map((p) => p.id),
              notice: null,
              round: 0,
            }
          : { kind: 'confirm', action, id: plugin.id },
      );
    }
  };
  const listed = (ids: readonly string[]): ListedPlugin[] =>
    ids.map((id) => {
      const found = all.find((p) => p.id === id);
      return { id, name: found?.name ?? id, state: found?.state ?? null };
    });
  const close = () => {
    setOpenId(null);
    setPurging(null);
    setAsking(null);
    setRefusal(null);
    stepUp.dismiss();
  };
  const refused = (id: string) => (refusal?.id === id ? refusal.message : null);
  const enabled = count('enabled');
  const updates = all.filter((p) => p.update).length;
  const onTab = (next: PluginsTab) => {
    setUpdating(null);
    setTab(next);
  };
  // Threads and Loops are Wrapt itself: with nothing beside them, no plugin is installed.
  const onlyCore = all.length > 0 && all.every((p) => p.core);

  return (
    <SectionFrame
      title="Plugins"
      lead="The installed plugins, what each needs and what needs it. Only admins can switch one on or off."
    >
      {tab === 'marketplaces' && (
        <MarketplacesPanel
          tab={tab}
          onTab={onTab}
          installedCount={onlyCore ? 0 : all.length}
          updates={updates}
          review={updating}
        />
      )}
      {tab === 'installed' && query.isPending && <LoadingState label="Loading plugins" />}
      {tab === 'installed' && query.isError && (
        <ErrorState
          title="Couldn't load plugins"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {tab === 'installed' && query.data && all.length === 0 && (
        <EmptyState title="No plugins installed">
          Installed plugins appear here with their state.
        </EmptyState>
      )}
      {tab === 'installed' && onlyCore && (
        <Panel title="Installed plugins">
          <PluginTabs tab={tab} onTab={onTab} installed={0} />
          <div className="p-3.5">
            <EmptyState
              title="No plugins installed"
              action={
                <Button
                  size="sm"
                  onClick={() => {
                    setTab('marketplaces');
                  }}
                >
                  Open Marketplaces
                </Button>
              }
            >
              Threads and Loops are part of Wrapt and work without plugins. You install a plugin
              from a marketplace.
            </EmptyState>
          </div>
        </Panel>
      )}
      {tab === 'installed' && all.length > 0 && !onlyCore && (
        <>
          <Panel
            title="Installed plugins"
            tools={
              <span className="text-sm text-fg-3">
                {enabled} enabled of {all.length} installed · {all.filter((p) => p.core).length}{' '}
                core
              </span>
            }
          >
            <PluginTabs tab={tab} onTab={onTab} installed={all.length} updates={updates} />
            <div className="px-3.5 pt-3">
              <SegmentedControl<Filter>
                label="Filter by state"
                value={filter}
                onValueChange={setFilter}
                options={FILTERS.map((value) => ({
                  value,
                  label: `${value === 'all' ? 'All' : stateLabel(value)} ${String(count(value))}`,
                }))}
              />
            </div>
            <Table label="Plugins" columns={COLUMNS}>
              {rows.map((p) => {
                const provides = modulesProvided(p, registry.modules);
                return (
                  <DataRow
                    key={p.id}
                    onOpen={() => {
                      setRefusal(null);
                      stepUp.dismiss();
                      setOpenId(p.id);
                    }}
                  >
                    <td>
                      <div className="font-medium">{p.name}</div>
                      <div className="font-mono text-sm text-fg-3">{p.id}</div>
                    </td>
                    <td>
                      <div className="font-mono">{p.version}</div>
                      {p.withdrawn === true && (
                        <div className="text-sm text-warn-ink">Withdrawn</div>
                      )}
                      {p.update && (
                        <div className="text-sm text-accent-ink">{p.update} is there</div>
                      )}
                    </td>
                    <td>
                      {p.kind}
                      <span className="text-fg-3"> · {tierName(p.tier)}</span>
                    </td>
                    <td>
                      <span className="flex flex-wrap items-center gap-1.5">
                        <StateBadge state={p.state} />
                        {p.state === 'enabled' && pluginProblems?.has(p.id) && (
                          <Pill variant="draft">Screens not loaded</Pill>
                        )}
                        {p.state === 'enabled' && pluginRefusals?.has(p.id) && (
                          <Pill variant="draft">Partly loaded</Pill>
                        )}
                      </span>
                    </td>
                    <td>
                      <span className="flex flex-wrap items-center gap-1.5">
                        {p.core ? (
                          <Pill>Core</Pill>
                        ) : (
                          <span className="text-fg-3">
                            {p.removable ? 'Removable' : 'Not removable'}
                          </span>
                        )}
                        {p.foundation === true && <Pill>Foundation</Pill>}
                      </span>
                    </td>
                    <td>
                      {provides.length > 0 ? (
                        <span className="flex flex-wrap gap-1.5">
                          {provides.map((m) => (
                            <Pill key={m.id}>{m.label}</Pill>
                          ))}
                        </span>
                      ) : (
                        <span className="text-fg-3">None</span>
                      )}
                    </td>
                  </DataRow>
                );
              })}
              {rows.length === 0 && (
                <tr>
                  <td colSpan={COLUMNS.length} className="text-fg-3">
                    No plugin is {filter === 'all' ? 'installed' : stateLabel(filter).toLowerCase()}
                    .
                  </td>
                </tr>
              )}
            </Table>
          </Panel>
          <p className="text-sm text-fg-3">
            Switching a plugin off stops its screens, API, tools and jobs for everyone and keeps its
            data.
          </p>
        </>
      )}
      {open && (
        <PluginDrawer
          plugin={open}
          all={all}
          busy={mutation.isPending || write.disabled}
          writeOff={write.label}
          error={purgeOpen === undefined ? refused(open.id) : null}
          prompt={purgeOpen === undefined ? stepUp.prompt : null}
          onAction={(action) => {
            start(open, action);
          }}
          onUpdate={() => {
            close();
            setUpdating({ marketplace: open.marketplace, plugin: open.id });
            setTab('marketplaces');
          }}
          onClose={close}
        />
      )}
      {asking?.kind === 'confirm' && asked && (
        <ConfirmDialog
          title={
            asking.action === 'disable' ? `Switch off ${asked.name}?` : `Remove ${asked.name}?`
          }
          description={
            asking.action === 'disable'
              ? 'Its screens, API, tools and jobs stop for everyone. Data is kept.'
              : `Remove puts ${asked.name} in maintenance: hidden and stopped, data kept. Purge deletes the data later.`
          }
          confirmLabel={asking.action === 'disable' ? 'Disable' : 'Remove'}
          busy={mutation.isPending || write.disabled}
          onConfirm={() => {
            run(asked, { action: asking.action, id: asked.id, key: newIdempotencyKey() });
          }}
          onClose={() => {
            setAsking(null);
          }}
        />
      )}
      {asking?.kind === 'chain' && asked && (
        <ChainDialog
          key={asking.round}
          action={asking.action}
          foundation={asked}
          dependents={listed(asking.ids)}
          lessCapable={usesWhenInstalled(asked, all).filter(
            (p) => p.state === 'enabled' && !asking.ids.includes(p.id),
          )}
          notice={asking.notice}
          busy={mutation.isPending || write.disabled}
          onConfirm={() => {
            run(asked, {
              action: asking.action,
              id: asked.id,
              key: newIdempotencyKey(),
              body: { cascade: { expected: asking.ids } },
            });
          }}
          onClose={() => {
            setAsking(null);
          }}
        />
      )}
      {asking?.kind === 'needs' && asked && (
        <NeedsDialog
          key={asking.round}
          plugin={asked}
          requirements={listed(asking.ids)}
          notice={asking.notice}
          busy={mutation.isPending || write.disabled}
          onConfirm={() => {
            run(asked, {
              action: 'enable',
              id: asked.id,
              key: newIdempotencyKey(),
              body: { with_requirements: asking.ids },
            });
          }}
          onClose={() => {
            setAsking(null);
          }}
        />
      )}
      {asking?.kind === 'restore' && asked && (
        <RestoreDialog
          key={asking.round}
          foundation={asked}
          candidates={restoreCandidates(asked, all)}
          requirements={listed(asking.ids)}
          notice={asking.notice}
          busy={mutation.isPending || write.disabled}
          onConfirm={(restore) => {
            const body: PluginEnableBody = {
              ...(asking.ids.length > 0 ? { with_requirements: asking.ids } : {}),
              ...(restore.length > 0 ? { restore } : {}),
            };
            run(asked, {
              action: 'enable',
              id: asked.id,
              key: newIdempotencyKey(),
              ...(Object.keys(body).length > 0 ? { body } : {}),
            });
          }}
          onClose={() => {
            setAsking(null);
          }}
        />
      )}
      {purgeOpen && (
        <PurgeDialog
          plugin={purgeOpen}
          busy={mutation.isPending}
          writeOff={write.disabled}
          error={refused(purgeOpen.id)}
          prompt={stepUp.prompt}
          counts={<PurgeCounts plugin={purgeOpen.id} />}
          onPurge={(confirm) => {
            run(purgeOpen, {
              action: 'purge',
              id: purgeOpen.id,
              key: newIdempotencyKey(),
              confirm,
            });
          }}
          onClose={() => {
            setPurging(null);
            setRefusal(null);
            stepUp.dismiss();
          }}
        />
      )}
    </SectionFrame>
  );
}
