import { Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import type { MouseEvent, ReactNode } from 'react';
import { Panel } from '@/shell/sdk';
import { importAccountsQuery, importConnectorsQuery, importUnattributedQuery } from '../api';
import { monthName, platformNamer, platformUnattributed } from '../import-model';
import { formatMoney } from '../model';
import { useSearchPatch } from '../hooks/useSearchPatch';

const LINK =
  'text-[12.5px] text-accent-ink underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-accent';

/** A link to the Ad import screen (`/campaigns?view=import`) that navigates in place. */
function ImportLink({ children }: { children: ReactNode }) {
  const patch = useSearchPatch();
  return (
    <a
      href="/campaigns?view=import"
      className={LINK}
      onClick={(event: MouseEvent<HTMLAnchorElement>) => {
        if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
        event.preventDefault();
        patch({ view: 'import' });
      }}
    >
      {children}
    </a>
  );
}

const Quiet = ({ children }: { children: ReactNode }) => (
  <p className="text-[12.5px] text-fg-3">{children}</p>
);

/**
 * The calm "Ad spend" band at the bottom of the Portfolio view (mockup `cpAdBand`, ADR-0108): it
 * is always drawn. It reads the ad accounts, and only when there are some, the unattributed spend
 * and the connector catalog; all requests are made only while the Portfolio view is open. A tile
 * is named by the catalog's connector name ("Google Ads"), else by the raw platform string, so no
 * name list lives here.
 */
export function AdSpendBand() {
  const accounts = useQuery(importAccountsQuery());
  // The band never breaks the Portfolio: a response of an unexpected shape reads as an error.
  const accountItems: unknown = (accounts.data as { items?: unknown } | undefined)?.items;
  const shaped = Array.isArray(accountItems);
  const connected = shaped && accountItems.length > 0;
  const unattributed = useQuery({ ...importUnattributedQuery(), enabled: connected });
  // The connector catalog names the platforms ("Google Ads"); an unknown one shows its raw string.
  const connectors = useQuery({ ...importConnectorsQuery(), enabled: connected });
  const platformName = platformNamer(connectors.data?.items ?? []);
  if (accounts.isPending) return null;
  if (accounts.isError || !shaped) {
    return (
      <Panel title="Ad spend">
        <Quiet>Could not load the ad spend.</Quiet>
      </Panel>
    );
  }
  if (!connected) {
    return (
      <Panel title="Ad spend">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <Quiet>No ad connector is connected.</Quiet>
          <ImportLink>Ad import</ImportLink>
        </div>
      </Panel>
    );
  }
  const unattributedItems: unknown = (unattributed.data as { items?: unknown } | undefined)?.items;
  const unattributedOk = Array.isArray(unattributedItems);
  const rows = unattributedOk ? platformUnattributed(unattributed.data?.items ?? []) : [];
  return (
    <Panel title="Unattributed ad spend" actions={<ImportLink>Open the mapping queue</ImportLink>}>
      {unattributed.isError || (unattributed.data !== undefined && !unattributedOk) ? (
        <Quiet>Could not load the unattributed ad spend.</Quiet>
      ) : unattributed.data === undefined ? (
        <Quiet>Loading the unattributed ad spend…</Quiet>
      ) : rows.length === 0 ? (
        <Quiet>Nothing is unattributed: every imported ad campaign is mapped or ignored.</Quiet>
      ) : (
        <div className="flex flex-col gap-2">
          <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface">
            {rows.map((row) => {
              const label = `${platformName(row.platform)}, ${monthName(row.month)}`;
              return (
                <div
                  key={row.platform}
                  role="group"
                  aria-label={label}
                  className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 pt-3 pb-2.5 first:border-l-0"
                >
                  <span className="text-[12px] text-fg-2">{label}</span>
                  <span className="text-[22px] leading-tight font-semibold tracking-[-0.02em]">
                    {formatMoney(row.amount)}
                  </span>
                  <span className="text-[12px] text-fg-3">
                    {String(row.objects)} unmapped {row.objects === 1 ? 'object' : 'objects'}
                  </span>
                </div>
              );
            })}
          </div>
          <p className="flex items-start gap-1.5 text-[12.5px] text-fg-3">
            <Icon icon={Info} size={14} className="mt-0.5 flex-none" />
            Unattributed spend belongs to no campaign and never enters a campaign&apos;s cost per
            stage.
          </p>
        </div>
      )}
    </Panel>
  );
}
