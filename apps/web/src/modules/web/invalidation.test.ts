import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { QueryClient } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const holder = vi.hoisted(() => ({ qc: undefined as unknown as QueryClient }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    holder.qc.invalidateQueries(filters),
}));

import {
  adminPropertiesQuery,
  channelRulesQuery,
  channelVersionsQuery,
  rebuildsQuery,
} from './admin/api';
import {
  companiesQuery,
  companyQuery,
  eventsTabQuery,
  goalsQuery,
  propertiesQuery,
  virtualEventsQuery,
  visitorQuery,
} from './api';
import {
  invalidateWeb,
  invalidateWebAdminProperties,
  invalidateWebChannelRules,
  invalidateWebCrm,
  invalidateWebGoals,
  invalidateWebSessionRebuilds,
  invalidateWebVirtualEvents,
} from './invalidation';

const KEYS = {
  properties: propertiesQuery().queryKey,
  goals: goalsQuery('www').queryKey,
  virtualEvents: virtualEventsQuery('www').queryKey,
  eventsTab: eventsTabQuery('www').queryKey,
  companies: companiesQuery('www').queryKey,
  company: companyQuery('www', 'acme.example').queryKey,
  visitor: visitorQuery('www', 'P-1').queryKey,
  adminProperties: adminPropertiesQuery().queryKey,
  channelRules: channelRulesQuery('www').queryKey,
  channelVersions: channelVersionsQuery('www').queryKey,
  rebuilds: rebuildsQuery('www').queryKey,
  overview: ['web', 'aux', 'overview', { property: 'www' }],
  live: ['web', 'aux', 'live', { property: 'www' }],
  other: ['tasks', 'list', 'tasks', {}],
} as const;

const stale = (key: readonly unknown[]): boolean | undefined =>
  holder.qc.getQueryState(key)?.isInvalidated;

function expectOnly(reached: readonly (readonly unknown[])[]): void {
  for (const key of Object.values(KEYS)) {
    expect(stale(key), JSON.stringify(key)).toBe(reached.includes(key));
  }
}

beforeEach(() => {
  holder.qc = new QueryClient();
  for (const key of Object.values(KEYS)) holder.qc.setQueryData(key, { ok: true });
});

describe('Web precise invalidation (ADR-0021 5a)', () => {
  it('a virtual event write reaches virtual events, the Events tab and the linked goals', async () => {
    await invalidateWebVirtualEvents();
    expectOnly([KEYS.virtualEvents, KEYS.eventsTab, KEYS.goals]);
  });

  it('a goal write reaches goals and the Events tab', async () => {
    await invalidateWebGoals();
    expectOnly([KEYS.goals, KEYS.eventsTab]);
  });

  it('a property admin write reaches the admin list and the property list', async () => {
    await invalidateWebAdminProperties();
    expectOnly([KEYS.adminProperties, KEYS.properties]);
  });

  it('saving channel rules reaches the rules and their versions', async () => {
    await invalidateWebChannelRules();
    expectOnly([KEYS.channelRules, KEYS.channelVersions]);
  });

  it('a rebuild request reaches the rebuilds only', async () => {
    await invalidateWebSessionRebuilds();
    expectOnly([KEYS.rebuilds]);
  });

  it('Add to CRM reaches the company, companies and visitor views', async () => {
    await invalidateWebCrm();
    expectOnly([KEYS.company, KEYS.companies, KEYS.visitor]);
  });

  it('Reload refreshes the whole module but not another module', async () => {
    await invalidateWeb();
    for (const key of Object.values(KEYS).filter((k) => k[0] === 'web'))
      expect(stale(key)).toBe(true);
    expect(stale(KEYS.other)).toBe(false);
  });
});

function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return sources(path);
    return /\.tsx?$/.test(name) && !/\.(test|stories)\.tsx?$/.test(name) ? [path] : [];
  });
}

describe('Web writes', () => {
  it('only invalidation.ts holds the module-wide predicate', () => {
    const offenders = sources(import.meta.dirname).filter(
      (p) =>
        !p.endsWith('invalidation.ts') &&
        /queryKey\[0\]\s*===\s*'web'/.test(readFileSync(p, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });

  it('writes never call invalidateWeb; only the Reload dialogs do', () => {
    const users = sources(import.meta.dirname)
      .filter((p) => /\binvalidateWeb\(\)/.test(readFileSync(p, 'utf8')))
      .map((p) => p.slice(import.meta.dirname.length + 1))
      .sort();
    expect(users).toEqual([
      join('components', 'GoalDialog.tsx'),
      join('components', 'VirtualEventDialog.tsx'),
    ]);
  });
});
