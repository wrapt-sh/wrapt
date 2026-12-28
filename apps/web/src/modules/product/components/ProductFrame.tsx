import { useQuery } from '@tanstack/react-query';
import type { ReactNode } from 'react';
import { useRouter } from '@tanstack/react-router';
import { ViewBarSlot, useAwaitsAdminSetup, useShortcut, useShortcutScope } from '@/shell/sdk';
import { propertiesQuery } from '../api';
import { PRODUCT_TABS } from '../tabs';
import type { AnalyticsProperty } from '../types';
import { AwaitsSetup } from './AwaitsSetup';
import { useSeenEvents } from './use-seen-events';

const SUFFIX = 'replaces Amplitude and PostHog';

/**
 * The sub-title of the mockup's `vProduct`: the app properties' names, then what it replaces. Only
 * admins can list the properties (`GET /analytics/properties`), so for everyone else the
 * namespace the screen reads stands in for the names.
 */
export function subtitle(
  properties: readonly AnalyticsProperty[] | undefined,
  namespace?: string,
): string {
  const names = (properties ?? [])
    .filter((p) => p.kind === 'app')
    .map((p) => p.name)
    .sort((a, b) => a.localeCompare(b));
  if (names.length > 0) return `${names.join(', ')} · ${SUFFIX}`;
  return namespace ? `${namespace} · ${SUFFIX}` : SUFFIX;
}

/**
 * The Product analytics frame (mockup `vProduct`, DT6a D11): the sub-title at the end of the view
 * bar and `actions` after it (a tab's own controls, filled by the tab). The title is the route's
 * `staticData.title` and the tabs are the manifest's. Before the first event, a member of a
 * project that nobody set up reads who can do it.
 */
export function ProductFrame({
  actions,
  namespace,
  children,
}: {
  actions?: ReactNode;
  /** The namespace the tab reads; the sub-title falls back to it when the properties are unreadable. */
  namespace?: string | undefined;
  children: ReactNode;
}) {
  const properties = useQuery(propertiesQuery());
  const awaits = useAwaitsAdminSetup('product');
  const seen = useSeenEvents(awaits);
  useShortcutScope('route:product');
  return (
    <>
      {PRODUCT_TABS.map((tab, i) => (
        <TabShortcut key={tab.id} index={i} />
      ))}
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {subtitle(properties.data?.items, namespace)}
        </p>
        {actions}
      </ViewBarSlot>
      <div className="min-h-0 min-w-0 px-6 pt-5 pb-8">
        {awaits && seen === false ? <AwaitsSetup /> : children}
      </div>
    </>
  );
}

/** `1` to `7` open the tabs in the order of the view bar (PRD-07 §6). */
function TabShortcut({ index }: { index: number }) {
  const router = useRouter();
  const tab = PRODUCT_TABS[index];
  useShortcut({
    id: `product.tab-${String(index + 1)}`,
    keys: String(index + 1),
    scope: 'route:product',
    group: 'Product analytics',
    label: `Open ${tab?.label ?? 'a tab'}`,
    run: () => {
      if (tab) void router.navigate({ to: tab.to } as never);
    },
  });
  return null;
}
