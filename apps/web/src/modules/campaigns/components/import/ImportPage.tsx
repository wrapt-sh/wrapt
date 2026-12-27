import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useCurrentUser } from '@/shell/sdk';
import { importAccountsQuery, importConnectorsQuery, importUnattributedQuery } from '../../api';
import {
  connectorCards,
  IMPORT_REFRESH_MS,
  importPageState,
  platformNamer,
} from '../../import-model';
import { useSearchPatch } from '../../hooks/useSearchPatch';
import { AccountList } from './AccountList';
import { ConnectorCards } from './ConnectorCards';
import { ImportEmpty } from './ImportEmpty';
import { MappingQueue } from './MappingQueue';

/**
 * `/campaigns?view=import` (mockup `cpImport`): the ad connector cards, the ad accounts and the
 * mapping queue. Four reads, only on this page: the connectors, the accounts, the unattributed
 * spend and the objects of the chosen filter. With no ad connector the page is one calm empty
 * state; a connector that is installed but not connected is a card that says so; accounts that
 * are all off get a notice. Switching accounts is for admins; mapping is for everyone who can
 * open Campaigns, and the server decides per campaign.
 */
export function ImportPage() {
  const patch = useSearchPatch();
  const admin = useCurrentUser().role === 'admin';
  // Bounded polling while the page is open; a hidden tab reads nothing (ADR-0108: no event frame
  // names these reads, so a change on the server shows within a minute).
  const refresh = { refetchInterval: IMPORT_REFRESH_MS, refetchIntervalInBackground: false };
  const connectors = useQuery({ ...importConnectorsQuery(), ...refresh });
  const accounts = useQuery({ ...importAccountsQuery(), ...refresh });
  const unattributed = useQuery({ ...importUnattributedQuery(), ...refresh });

  const loaded = connectors.data !== undefined && accounts.data !== undefined;
  const failed = connectors.isError ? connectors : accounts.isError ? accounts : undefined;
  const connectorItems = connectors.data?.items ?? [];
  const accountItems = accounts.data?.items ?? [];
  const cards = connectorCards(connectorItems, accountItems, unattributed.data?.items ?? []);
  const state = importPageState(cards);
  const platformName = platformNamer(connectorItems);

  return (
    <div className="mx-auto flex max-w-[980px] flex-col gap-[22px] px-7 pt-[22px] pb-10 max-[900px]:px-4">
      <header className="flex flex-col gap-2">
        <Button
          variant="ghost"
          size="sm"
          className="-ml-2 self-start"
          onClick={() => {
            patch({ view: undefined });
          }}
        >
          ← All campaigns
        </Button>
        <h2 className="text-[21px] leading-tight font-semibold tracking-[-0.015em]">Ad import</h2>
        <p className="text-fg-3">
          Daily spend, impressions and reach read from the ad platforms, read-only. Hand entries are
          never changed.
        </p>
      </header>
      {failed !== undefined ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-md">
          <p className="text-bad-ink">
            Could not load the ad import. {toApiError(failed.error).message}
          </p>
          <Button
            size="sm"
            onClick={() => {
              void failed.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : !loaded ? (
        <p role="status" className="text-md text-fg-3">
          Loading the ad import…
        </p>
      ) : state === 'none' ? (
        <ImportEmpty admin={admin} />
      ) : (
        <>
          <ConnectorCards
            cards={cards}
            admin={admin}
            unattributed={
              unattributed.data !== undefined ? 'ready' : unattributed.isError ? 'error' : 'loading'
            }
            onRetry={() => {
              void unattributed.refetch();
            }}
          />
          {state === 'connect' ? null : (
            <>
              <AccountList
                accounts={accountItems}
                platformName={platformName}
                admin={admin}
                noneOn={state === 'all-off'}
              />
              <MappingQueue accounts={accountItems} platformName={platformName} />
            </>
          )}
        </>
      )}
    </div>
  );
}
