import { useQuery } from '@tanstack/react-query';
import { useCallback, useMemo, useSyncExternalStore } from 'react';
import { campaignImportQuery, importConnectorsQuery } from '../api';
import { IMPORT_REFRESH_MS, platformNamer } from '../import-model';

/*
 * The "Show ad sources" switch of a campaign page (CM6d, master ruling M3). An untouched campaign
 * page makes no import request; turning the switch on reads the campaign's import summary (and the
 * connector list for the platform names), then again every minute while the switch stays on. The switch is remembered in this browser, and
 * one hook serves the spend panel and the funnel, so both share one query and one switch.
 */

const SOURCES_KEY = 'campaigns.adSources';
/** The "Keep both" choice for one overlapping hand entry of one campaign, per browser. */
export const keptKey = (campaign: string, entry: string): string =>
  `campaigns.overlapKept.${campaign}.${entry}`;

const listeners = new Set<() => void>();
/** Used only when the browser refuses `localStorage` (private window, blocked site data). */
const memory = new Map<string, string>();

function readStored(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return memory.get(key) ?? null;
  }
}

function writeStored(key: string, on: boolean): void {
  try {
    if (on) window.localStorage.setItem(key, '1');
    else window.localStorage.removeItem(key);
  } catch {
    if (on) memory.set(key, '1');
    else memory.delete(key);
  }
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** A boolean kept in `localStorage` (guarded), shared by every component that reads the key. */
export function useStoredFlag(key: string): [boolean, (on: boolean) => void] {
  const on = useSyncExternalStore(
    subscribe,
    () => readStored(key) === '1',
    () => false,
  );
  const set = useCallback(
    (next: boolean) => {
      writeStored(key, next);
    },
    [key],
  );
  return [on, set];
}

/**
 * The ad-sources state of campaign `key`: the switch, the summary (read only while on) and the
 * platform namer (the connector catalog's names while on, else the raw platform string).
 */
export function useAdSources(key: string) {
  const [on, setOn] = useStoredFlag(SOURCES_KEY);
  // Bounded polling, only while the switch is on and the tab is visible (never in the background).
  const refresh = { refetchInterval: IMPORT_REFRESH_MS, refetchIntervalInBackground: false };
  const summary = useQuery({ ...campaignImportQuery(key), enabled: on, ...refresh });
  const connectors = useQuery({ ...importConnectorsQuery(), enabled: on, ...refresh });
  const items = connectors.data?.items;
  const name = useMemo(() => platformNamer(items ?? []), [items]);
  return { on, setOn, summary, name };
}
