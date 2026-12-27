import { Button, Menu, MenuContent, MenuRadioGroup, MenuRadioItem, MenuTrigger } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useRouter } from '@tanstack/react-router';
import { Suspense } from 'react';
import {
  SavedViewMenu,
  ViewBarSlot,
  useCurrentUser,
  useModuleEnabled,
  usePluginEnabled,
} from '@/shell/sdk';
import {
  companiesQuery,
  eventsTabQuery,
  goalsQuery,
  propertiesQuery,
  virtualEventsQuery,
} from '../api';
import { firstProductionHost } from '../format';
import { ADMIN_HREF, canWrite, isAdmin } from '../permissions';
import type { WebSearch } from '../search-params';
import { layoutOf, reportState, searchOf, searchOfLayout, type ReportState } from '../report';
import { TABS, type Tab } from '../types';
import { Companies } from './Companies';
import { EventsTab } from './EventsTab';
import { Overview } from './Overview';
import { RangeControl } from './RangeControl';

const TAB_LABEL: Record<Tab, string> = {
  overview: 'Overview',
  companies: 'Companies',
  events: 'Events',
};
const TAB_CLASS =
  'inline-flex h-6.5 cursor-pointer items-center rounded-sm border border-transparent px-2.5 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg aria-[current=page]:border-line-2 aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-sm';

/**
 * The Web analytics frame (mockup `vWeb`, DT5a D10): the view bar's tabs, the sub-title with the
 * property's host (a property menu when there is more than one) and, on Overview, the range
 * control. The title "Web analytics" is the route's `staticData.title`.
 */
export function WebScreen({ search }: { search: WebSearch }) {
  const user = useCurrentUser();
  const router = useRouter();
  const properties = useQuery(propertiesQuery());
  const web = (properties.data?.items ?? [])
    .filter((p) => p.kind === 'web')
    .sort((a, b) => a.name.localeCompare(b.name));
  const property = web.find((p) => p.slug === search.property) ?? web[0];
  const tab: Tab = search.tab ?? 'overview';
  const state = reportState(search);
  const slug = property?.slug ?? '';
  const events = useQuery({ ...virtualEventsQuery(slug), enabled: slug !== '' });
  const goals = useQuery({ ...goalsQuery(slug), enabled: slug !== '' });
  const eventsTab = useQuery({ ...eventsTabQuery(slug), enabled: slug !== '' });
  // The tab count (DT5a: none until there is data): the unfiltered rows of the last 7 days.
  const companies = useQuery({ ...companiesQuery(slug), enabled: slug !== '' });
  const crmModule = useModuleEnabled('crm');
  const crmPlugin = usePluginEnabled('crm');
  const crmEnabled = crmModule && crmPlugin;

  const setSearch = (patch: Partial<WebSearch>): void => {
    void router.navigate({
      to: '.',
      search: (previous: Record<string, unknown>) => {
        const next: Record<string, unknown> = { ...previous, ...patch };
        for (const [k, v] of Object.entries(next))
          if (v === undefined) Reflect.deleteProperty(next, k);
        return next;
      },
      replace: true,
    } as never);
  };

  if (properties.isPending) {
    return (
      <p role="status" className="px-6 pt-5 text-fg-3">
        Loading
      </p>
    );
  }
  if (properties.isError) {
    return (
      <p role="alert" className="px-6 pt-5 text-bad-ink">
        Web analytics could not be loaded.
      </p>
    );
  }
  if (!property) {
    return (
      <div className="px-6 pt-5">
        <p className="text-md">No website property exists yet.</p>
        {isAdmin(user.role) ? (
          <p className="mt-1 text-fg-2">
            <Link
              to="/admin/$section"
              params={{ section: ADMIN_HREF.slice('/admin/'.length) }}
              className="text-accent-ink hover:underline"
            >
              Add one in admin
            </Link>
          </p>
        ) : (
          <p className="mt-1 text-fg-2">An admin can add one.</p>
        )}
      </div>
    );
  }

  const host = firstProductionHost(property);
  const eventCount = eventsTab.data?.events.length;
  const companyCount = companies.data?.has_data ? companies.data.rows.length : undefined;
  return (
    <>
      <ViewBarSlot placement="tabs">
        <nav aria-label="Web analytics sections" className="flex items-center gap-1 py-1">
          {TABS.map((id) => (
            <button
              key={id}
              type="button"
              className={TAB_CLASS}
              aria-current={tab === id ? 'page' : undefined}
              onClick={() => {
                setSearch({ tab: id === 'overview' ? undefined : id });
              }}
            >
              {TAB_LABEL[id]}
              {(id === 'events' ? eventCount : id === 'companies' ? companyCount : undefined) !==
              undefined ? (
                <span className="ml-1.5 font-mono text-[11px] text-fg-2 tabular-nums">
                  {id === 'events' ? eventCount : companyCount}
                </span>
              ) : null}
            </button>
          ))}
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[40vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {web.length > 1 ? (
            <Menu>
              <MenuTrigger
                aria-label={`Property: ${property.name}, ${host}`}
                className="cursor-pointer text-fg-2 underline decoration-dotted underline-offset-2 hover:text-fg"
              >
                {host}
              </MenuTrigger>
              <MenuContent>
                <MenuRadioGroup
                  value={property.slug}
                  onValueChange={(value: string) => {
                    setSearch({ property: value });
                  }}
                >
                  {web.map((p) => (
                    <MenuRadioItem key={p.slug} closeOnClick value={p.slug}>
                      {p.name}
                    </MenuRadioItem>
                  ))}
                </MenuRadioGroup>
              </MenuContent>
            </Menu>
          ) : (
            host
          )}
          {' · replaces GA4 and GTM'}
        </p>
        {tab === 'overview' ? (
          <>
            <Suspense fallback={null}>
              <SavedViewMenu
                collection="web_overview"
                query={{}}
                layout={layoutOf(state)}
                onApply={(view) => {
                  setSearch({
                    ...searchOf({ range: 30, compare: 'previous', filters: [] }),
                    ...searchOfLayout(view.layout),
                  });
                }}
              />
            </Suspense>
            <RangeControl
              state={state}
              onChange={(next) => {
                setSearch(searchOf(next));
              }}
            />
          </>
        ) : null}
      </ViewBarSlot>
      <div className="px-6 pt-5 pb-8">
        {tab === 'overview' ? (
          <Overview
            property={property}
            admin={isAdmin(user.role)}
            state={state}
            onState={(next: ReportState) => {
              setSearch(searchOf(next));
            }}
          />
        ) : tab === 'companies' ? (
          <Companies
            property={property}
            filters={{ identified: search.identified, crm: search.crm }}
            onFilters={(next) => {
              setSearch({ identified: next.identified, crm: next.crm });
            }}
            selected={search.company}
            visitor={search.visitor}
            onSelect={(company) => {
              setSearch({ company, visitor: undefined });
            }}
            onVisitor={(person) => {
              setSearch({ visitor: person });
            }}
            canAdd={canWrite(user.role) && crmEnabled}
          />
        ) : eventsTab.isError || events.isError || goals.isError ? (
          <div role="alert" className="flex items-center gap-3 text-bad-ink">
            <span>The Events tab could not be loaded.</span>
            <Button
              size="sm"
              onClick={() => {
                for (const q of [eventsTab, events, goals]) if (q.isError) void q.refetch();
              }}
            >
              Retry
            </Button>
          </div>
        ) : (
          <EventsTab
            property={property.slug}
            rows={eventsTab.data?.events ?? []}
            tabGoals={eventsTab.data?.goals ?? []}
            events={events.data?.items ?? []}
            goals={goals.data?.items ?? []}
            writable={canWrite(user.role)}
            loading={eventsTab.isPending || events.isPending || goals.isPending}
          />
        )}
      </div>
    </>
  );
}
