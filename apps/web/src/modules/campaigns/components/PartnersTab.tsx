import { Button, Icon, SegmentedControl } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { partnersQuery } from '../api';
import { useSearchPatch } from '../hooks/useSearchPatch';
import type { CampaignSearch } from '../search-params';
import type { Campaign } from '../types';
import { AddPartnerDialog } from './AddPartnerDialog';
import { PartnerDetail } from './PartnerDetail';
import { PartnersBoard } from './PartnersBoard';
import { PartnersTable } from './PartnersTable';

type View = 'board' | 'table';

const VIEWS = [
  { value: 'board', label: 'Board' },
  { value: 'table', label: 'Table' },
] as const;

/**
 * The Partners tab (mockup `cpPartners`): the pipeline board or the table by partner, the panel
 * of the selected partner, and adding a partner. A reader sees the same without the buttons.
 */
export function PartnersTab({
  campaign,
  editable,
  partnerId,
}: {
  campaign: Campaign;
  editable: boolean;
  /** The partner the URL selects (`?partner=`); it survives the Google sign-in of Send email. */
  partnerId?: string | undefined;
}) {
  const patchSearch = useSearchPatch<CampaignSearch>();
  const partners = useQuery(partnersQuery(campaign.key));
  const [view, setView] = useState<View>('board');
  const [chosen, setChosen] = useState<string>();
  const picked = chosen ?? partnerId;
  const setPicked = (id: string | undefined): void => {
    setChosen(id);
    patchSearch({ partner: id });
  };
  const [adding, setAdding] = useState(false);

  if (partners.isPending)
    return (
      <p role="status" className="text-md text-fg-3">
        Loading partners…
      </p>
    );
  if (partners.isError)
    return (
      <div role="alert" className="flex flex-col items-start gap-2 text-md text-bad-ink">
        Could not load the partners.
        <Button
          size="sm"
          onClick={() => {
            void partners.refetch();
          }}
        >
          Try again
        </Button>
      </div>
    );

  const items = partners.data.items;
  // The first partner is selected until one is picked, and again when the picked one is gone.
  const selected = items.find((p) => p.id === picked) ?? items[0];
  const add = editable ? (
    <Button
      size="sm"
      onClick={() => {
        setAdding(true);
      }}
    >
      <Icon icon={Plus} size={14} />
      Add partner
    </Button>
  ) : null;

  return (
    <div className="flex flex-col gap-3.5">
      {items.length === 0 ? (
        <div className="flex flex-col items-start gap-3">
          <p className="py-6 text-sm text-fg-3">
            This campaign has no partners. The tracker is for thought leadership and partnership
            campaigns.
          </p>
          {add}
        </div>
      ) : (
        <>
          <div className="flex items-center gap-2">
            <SegmentedControl<View>
              label="Partners view"
              value={view}
              options={VIEWS}
              onValueChange={setView}
            />
            <span className="flex-1" />
            {add}
          </div>
          {view === 'board' ? (
            <PartnersBoard partners={items} selectedId={selected?.id} onSelect={setPicked} />
          ) : (
            <PartnersTable partners={items} selectedId={selected?.id} onSelect={setPicked} />
          )}
          {selected ? (
            <PartnerDetail
              key={selected.id}
              campaign={campaign}
              partner={selected}
              editable={editable}
              onDeleted={() => {
                setPicked(undefined);
              }}
            />
          ) : null}
        </>
      )}
      {adding ? (
        <AddPartnerDialog
          campaign={campaign}
          open
          onOpenChange={(open) => {
            if (!open) setAdding(false);
          }}
          onAdded={setPicked}
        />
      ) : null}
    </div>
  );
}
