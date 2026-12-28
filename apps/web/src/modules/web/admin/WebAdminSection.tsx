import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useRouter, useRouterState } from '@tanstack/react-router';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { ViewBarSlot } from '@/shell/sdk';
import { TD, TH } from '../components/parts';
import { adminPropertiesQuery } from './api';
import { ChannelsPanel } from './ChannelsPanel';
import { RebuildsPanel } from './RebuildsPanel';
import { CreatePropertyDialog } from './CreatePropertyDialog';
import { AdminPanel } from './parts';
import { PropertySettings } from './PropertySettings';

const KIND_LABEL = { web: 'Web', app: 'App', server: 'Server' } as const;

/**
 * Admin > Web analytics (DT5a A11/A12, mockup `poolBody` and `threadSettingsBody` style): the
 * properties, and for the selected one (`?property=<slug>`) its settings, keys, snippet, consent
 * and channel rules. *New property* is in the view bar, as Admin > Projects has it, and beside it
 * *Set up again*, which opens the first-launch setup with the site's current answers.
 */
export function WebAdminSection() {
  const router = useRouter();
  const search: Record<string, unknown> = useRouterState({ select: (s) => s.location.search });
  const properties = useQuery(adminPropertiesQuery());
  const [creating, setCreating] = useState(false);
  const items = [...(properties.data?.items ?? [])].sort((a, b) => a.name.localeCompare(b.name));
  const selected = items.find((p) => p.slug === search.property) ?? items[0];

  // The setup is about a site: the selected one, else it takes the first.
  const site = selected?.kind === 'web' ? selected : undefined;

  const select = (slug: string): void => {
    void router.navigate({
      to: '.',
      search: (previous: Record<string, unknown>) => ({ ...previous, property: slug }),
      replace: true,
    } as never);
  };

  return (
    <div className="flex flex-col gap-4">
      <ViewBarSlot placement="end">
        <Button
          size="sm"
          nativeButton={false}
          render={
            <Link
              to="/web"
              search={{ setup: 1, ...(site === undefined ? {} : { property: site.slug }) }}
            />
          }
        >
          Set up again
        </Button>
        <Button
          size="sm"
          variant="primary"
          onClick={() => {
            setCreating(true);
          }}
        >
          <Icon icon={Plus} />
          New property
        </Button>
      </ViewBarSlot>
      <AdminPanel title="Properties" note="Where a site, an app or a server sends its events">
        {properties.isPending ? <p className="text-md text-fg-3">Loading properties…</p> : null}
        {properties.isError ? (
          <p className="text-md text-fg-2">Could not load the properties.</p>
        ) : null}
        {properties.data && items.length === 0 ? (
          <p className="text-md text-fg-3">No properties yet.</p>
        ) : null}
        {items.length > 0 ? (
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-md">
              <caption className="sr-only">Properties</caption>
              <thead>
                <tr>
                  <th className={TH}>Name</th>
                  <th className={TH}>Kind</th>
                  <th className={TH}>Hosts</th>
                  <th className={TH}>Time zone</th>
                </tr>
              </thead>
              <tbody>
                {items.map((p) => (
                  <tr
                    key={p.slug}
                    className="group/row cursor-pointer hover:bg-hover aria-[current=true]:bg-sunken"
                    aria-current={p.slug === selected?.slug ? 'true' : undefined}
                    onClick={() => {
                      select(p.slug);
                    }}
                  >
                    <td className={TD}>
                      <button
                        type="button"
                        className="cursor-pointer text-left font-medium"
                        aria-label={`Open ${p.name}`}
                        onClick={(e) => {
                          e.stopPropagation();
                          select(p.slug);
                        }}
                      >
                        {p.name}
                      </button>
                    </td>
                    <td className={TD}>{KIND_LABEL[p.kind]}</td>
                    <td className={`${TD} font-mono text-[12px]`}>
                      {p.hosts.length === 0 ? (
                        <span className="text-fg-3">–</span>
                      ) : (
                        p.hosts.map((h) => h.host).join(', ')
                      )}
                    </td>
                    <td className={TD}>{p.timezone}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
      </AdminPanel>
      {selected ? (
        <>
          <PropertySettings property={selected} />
          {selected.kind === 'web' ? (
            <>
              <ChannelsPanel property={selected.slug} />
              <RebuildsPanel property={selected.slug} timezone={selected.timezone} />
            </>
          ) : null}
        </>
      ) : null}
      <CreatePropertyDialog
        open={creating}
        properties={items}
        onClose={() => {
          setCreating(false);
        }}
        onCreated={select}
      />
    </div>
  );
}
