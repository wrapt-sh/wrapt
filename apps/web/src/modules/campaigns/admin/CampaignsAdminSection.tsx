import { Tabs, TabsList, TabsPanel, TabsTab } from '@wrapt/ui';
import { lazy, Suspense, useState } from 'react';
import { CurrencySetting } from './CurrencySetting';

const TemplateEditor = lazy(() =>
  import('./TemplateEditor').then((m) => ({ default: m.TemplateEditor })),
);

const TABS = [
  ['currency', 'Currency'],
  ['templates', 'Templates'],
] as const;
type AdminTab = (typeof TABS)[number][0];

/**
 * Admin > Campaigns (ADR-0107, plan decision 3): the company currency with the rows in another
 * currency, and the template editor as a second tab. The manifest shows it to admins only. The
 * tab is local state: nothing about it belongs in a link.
 */
export function CampaignsAdminSection() {
  const [tab, setTab] = useState<AdminTab>('currency');
  return (
    <section aria-label="Campaigns" className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold">Campaigns</h2>
        <p className="max-w-prose text-md text-fg-2">
          The company currency every campaign amount is in, and the templates new campaigns start
          from.
        </p>
      </div>
      <Tabs
        value={tab}
        onValueChange={(next) => {
          if (TABS.some(([value]) => value === next)) setTab(next as AdminTab);
        }}
        className="gap-4"
      >
        <TabsList
          aria-label="Campaigns admin tabs"
          className="m-0 w-fit gap-0 rounded-md border border-line bg-sunken p-0.5"
        >
          {TABS.map(([value, label]) => (
            <TabsTab key={value} value={value}>
              {label}
            </TabsTab>
          ))}
        </TabsList>
        <TabsPanel value="currency">{tab === 'currency' ? <CurrencySetting /> : null}</TabsPanel>
        <TabsPanel value="templates">
          {tab === 'templates' ? (
            <Suspense
              fallback={
                <p role="status" className="text-sm text-fg-3">
                  Loading the templates…
                </p>
              }
            >
              <TemplateEditor />
            </Suspense>
          ) : null}
        </TabsPanel>
      </Tabs>
    </section>
  );
}
