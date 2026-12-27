/**
 * The realtime boot step (plan 4.5, extension point E2b; D12, D14, D19, D21, D25, D26).
 *
 * Runs after the persistence step (the cache is restored, the data layer is installed). It
 *
 * 1. creates the `RealtimeClient` (`ws(s)://<host>/api/v1/ws`, `client: web/<release>`, the
 *    `feed_seq` saved with the cache as the resume point);
 * 2. attaches it to the query client with every hook of 4.5 wired to the data layer, so the write
 *    ledger stays the one writer of entity copies and a quarantine purges the ledger, advances
 *    the generation and drops the persisted entries;
 * 3. holds `user:me` for the session (no inbox UI is needed) and the topics of every restored
 *    query, released 30 s after the first `welcome` unless an observer has taken them (D12b);
 * 4. feeds the connection state to the status store, the release and maintenance frames to their
 *    stores, and the `feed_seq` to persistence;
 * 5. only then calls `connect()`.
 */
import {
  attachToQueryClient,
  defaultTopicsFor,
  RealtimeClient,
  USER_TOPIC,
  type RealtimeRegistry,
  type WebSocketConstructor,
} from '@wrapt/api-client/realtime';
import { RealtimeProvider } from '@wrapt/api-client/realtime/react';
import { parseRef } from '@wrapt/api-client/refs';
import { createElement } from 'react';
import type { BootStep } from '@/boot/boot';
import { redirectToLogin, refetchBootstrap } from '@/boot/bootstrap';
import { release as appRelease } from '@/release';
import { maintenanceStore, type MaintenanceStore } from '@/shell/system/maintenance-store';
import { moveStore, type MoveStore } from '@/shell/system/move-store';
import { statusStore, type StatusStore } from '@/shell/system/status-store';
import { versionStore, type VersionStore } from '@/shell/system/version-store';
import { getDataLayer } from './current';
import type { DataLayer } from './layer';
import { isLateCoverage } from './late-coverage';
import { clearClientState } from './session';

export interface RealtimeStepOptions {
  /** Tests inject the mock socket's constructor; defaults to the global `WebSocket`. */
  WebSocket?: WebSocketConstructor;
  /** Defaults to this page's release. */
  release?: string;
  /** Defaults to the app's stores. */
  status?: StatusStore;
  version?: VersionStore;
  maintenance?: MaintenanceStore;
  move?: MoveStore;
  /** How long the boot-time holds of restored queries last after the first `welcome` (default 30 s). */
  restoredHoldMs?: number;
  /** While project isolation is off, how often bootstrap is refetched (default 5 minutes). */
  isolationPollMs?: number;
}

/** The registry the bridge needs, from the manifests the viewer sees (through the data layer). */
export function registryFromLayer(layer: DataLayer): RealtimeRegistry {
  return {
    topicsFor: (key) => defaultTopicsFor(key),
    entityFor: (ref) => {
      const parsed = parseRef(ref);
      if (!parsed.ok || parsed.value.type !== 'key') return undefined;
      const spec = layer.registry.refSpecFor(parsed.value.prefix);
      if (!spec) return undefined;
      const owner = layer.registry.modules.find((m) => m.refs?.includes(spec));
      const child = parsed.value.child;
      const collection = (child && spec.childCollections?.[child.kind]) ?? spec.collection;
      return { module: owner?.id ?? 'shell', collection };
    },
  };
}

function socketUrl(host: string, secure: boolean): string {
  return `${secure ? 'wss' : 'ws'}://${host}/api/v1/ws`;
}

export function createRealtimeStep(options: RealtimeStepOptions = {}): BootStep {
  return async ({ bootstrap, api, queryClient, location }) => {
    const layer = getDataLayer();
    const { ledger, generation, readEpochs, persistence } = layer;
    const release = options.release ?? appRelease;
    const status = options.status ?? statusStore;
    const version = options.version ?? versionStore;
    const maintenance = options.maintenance ?? maintenanceStore;
    const move = options.move ?? moveStore;
    const url = new URL(location.href);

    // D14: bootstrap again after `identity.grant.changed` and after every reconnection. A real
    // change of role, data classes, features or modules drops the persisted cache and reloads;
    // a lost session goes to sign-in. One check at a time.
    let checking = false;
    const checkAccess = (): void => {
      if (checking) return;
      checking = true;
      void (async () => {
        try {
          const outcome = await refetchBootstrap(api, bootstrap);
          if (outcome === 'changed') {
            if (isolationTimer !== undefined) clearInterval(isolationTimer);
            await clearClientState();
            // A reload, not `assign(href)`: at a URL with a fragment that only moves to it.
            location.reload();
          } else if (outcome === 'unauthenticated') {
            await clearClientState();
            redirectToLogin(location);
          }
        } finally {
          checking = false;
        }
      })();
    };

    // Projects are on by default (ADR-0112): a workspace that boots with isolation off turns it on
    // by itself. While it is off, look again every few minutes; `checkAccess` reloads the page
    // once the answer differs (isolation on, or a changed project list), and the new page boots
    // with the new mode. No timer runs once isolation is on.
    let isolationTimer: ReturnType<typeof setInterval> | undefined;
    if (!bootstrap.isolation) {
      isolationTimer = setInterval(checkAccess, options.isolationPollMs ?? 5 * 60_000);
    }

    const resumeFeedSeq = await persistence?.restoredFeedSeq();
    const client = new RealtimeClient({
      url: socketUrl(url.host, url.protocol === 'https:'),
      client: `web/${release}`,
      ...(options.WebSocket ? { WebSocket: options.WebSocket } : {}),
      ...(resumeFeedSeq === undefined ? {} : { resumeFeedSeq }),
      onAuthEnded: () => {
        void clearClientState().then(() => redirectToLogin(location));
      },
      onRelease: (info) => {
        version.getState().onServerRelease(info);
      },
      onMaintenance: (info) => {
        maintenance.getState().setMaintenance(info);
      },
      // OV4f: the banner follows `moving`; once `moved` this computer answers 410, so reload and
      // the boot shows where Wrapt went.
      onMove: (info) => {
        move.getState().setMove(info);
        if (info.state === 'moved') location.reload();
      },
      onReconnected: checkAccess,
      // D12c: a restored query whose topic did not fit the 200 cap is stale, not replayed.
      onLimit: (topic) => {
        void readEpochs.invalidate({
          predicate: (q) => defaultTopicsFor(q.queryKey).includes(topic),
        });
      },
    });

    if (isLateCoverage(layer.coverage)) {
      layer.coverage.bind({
        whenCovered: (topics, o) => client.whenCovered(topics, o),
        isCovered: (topic) => client.isCovered(topic),
      });
    }
    persistence?.setFeedSeqSource(() => client.feedSeq);

    const attachment = attachToQueryClient(queryClient, client, registryFromLayer(layer), {
      pending: {
        isPendingOrRecent: (key) => ledger.isPendingOrRecent(key),
        hasPending: (ref) => ledger.hasPending(ref),
      },
      onDeferred: (ref) => {
        ledger.markDeferred(ref);
      },
      // Inline data is a server snapshot: the ledger decides (generation, version), attach's
      // direct-write fallback is never used.
      writeEntity: (ref, data) => {
        ledger.applyServer(ref, data, generation.current());
      },
      evictEntity: (ref) => {
        ledger.evict(ref);
      },
      quarantine: ({ keys, refs }) => {
        generation.advance(); // Also publishes the access change to auxiliary readers.
        ledger.purge(refs);
        persistence?.markIneligible(keys);
        void persistence?.drop(keys);
      },
      invalidate: (filters) => readEpochs.invalidate(filters),
      onResync: (keys) => {
        layer.accessChanged();
        void persistence?.drop(keys);
      },
      onGrantChanged: checkAccess,
    });
    const offSettled = ledger.onSettled((ref) => {
      attachment.settled(ref);
    });

    // The session's own topic, and the topics of every restored query (nothing observes them yet).
    const releaseUser = client.hold(USER_TOPIC);
    const restored = queryClient
      .getQueryCache()
      .getAll()
      .map((q) => q.queryKey);
    const releaseRestored = attachment.holdTopicsFor(restored);
    let restoredTimer: ReturnType<typeof setTimeout> | undefined;
    let released = false;
    const dropRestoredHolds = (): void => {
      if (released) return;
      released = true;
      if (restoredTimer !== undefined) clearTimeout(restoredTimer);
      releaseRestored();
    };
    const offWelcome = client.onFrame('welcome', () => {
      offWelcome();
      if (restoredTimer === undefined && !released) {
        restoredTimer = setTimeout(dropRestoredHolds, options.restoredHoldMs ?? 30_000);
      }
    });

    const publishState = (): void => {
      const { status: s, downSince } = client.getState();
      status.getState().setConnection({ state: s === 'idle' ? 'connecting' : s, downSince });
    };
    const offState = client.onState(publishState);
    publishState();

    client.connect();

    return {
      wrap: (children) => createElement(RealtimeProvider, { client }, children),
      dispose: () => {
        if (isolationTimer !== undefined) clearInterval(isolationTimer);
        offState();
        offWelcome();
        offSettled();
        dropRestoredHolds();
        attachment.detach();
        releaseUser();
        client.stop();
        if (isLateCoverage(layer.coverage)) layer.coverage.bind(undefined);
        persistence?.setFeedSeqSource(() => undefined);
      },
    };
  };
}
