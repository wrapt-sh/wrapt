import { Tabs, TabsList, TabsTab, TabsPanel } from '@wrapt/ui';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { adminSearchSchema, type AdminSearch } from '@/shell/routes/search-params';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { useShellServices } from '@/shell/services';
import { WriteNote } from '@/shell/states/WriteGate';
import { SettingsPanel } from './SettingsPanel';
import { EventsPanel } from './EventsPanel';
import { JobsPanel } from './JobsPanel';
import { SearchPanel } from './SearchPanel';

const tabs = ['settings', 'events', 'jobs', 'search'] as const;

/** SHL-FR-93: shareable System tabs, filters and inspection drawers. */
export function SystemSection() {
  const router = useRouter();
  const raw = useRouterState({ select: (state) => state.location.search });
  const search = adminSearchSchema.parse(raw);
  const { user } = useShellServices();
  if (user.role !== 'admin') return null;
  const tab = search.tab ?? 'settings';
  const onChange = (patch: Partial<AdminSearch>) => {
    void router.navigate({
      to: '.',
      search: (previous: Record<string, unknown>) => ({ ...previous, ...patch }),
      resetScroll: false,
    } as never);
  };
  return (
    <SectionFrame
      title="System"
      lead="Runtime settings, event delivery, background work and search."
    >
      {tab !== 'settings' && <WriteNote />}
      <Tabs
        value={tab}
        onValueChange={(next) => {
          if (tabs.includes(next as typeof tab)) onChange({ tab: next as typeof tab });
        }}
        className="gap-5"
      >
        <TabsList
          aria-label="System tabs"
          className="m-0 w-fit gap-0 rounded-md border border-line bg-sunken p-0.5"
        >
          {tabs.map((value) => (
            <TabsTab key={value} value={value}>
              {value[0]?.toUpperCase()}
              {value.slice(1)}
            </TabsTab>
          ))}
        </TabsList>
        <TabsPanel value="settings">
          {tab === 'settings' && <SettingsPanel search={search} onChange={onChange} />}
        </TabsPanel>
        <TabsPanel value="events">
          {tab === 'events' && <EventsPanel search={search} onChange={onChange} />}
        </TabsPanel>
        <TabsPanel value="jobs">
          {tab === 'jobs' && <JobsPanel search={search} onChange={onChange} />}
        </TabsPanel>
        <TabsPanel value="search">{tab === 'search' && <SearchPanel />}</TabsPanel>
      </Tabs>
    </SectionFrame>
  );
}
