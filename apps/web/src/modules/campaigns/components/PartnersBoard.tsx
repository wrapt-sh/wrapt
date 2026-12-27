import { cn, Pill } from '@wrapt/ui';
import { gaveSummary, groupByStage, trafficText } from '../partners-model';
import type { Partner } from '../types';

/** One partner card (mockup `.kcard`): name, outlet, what we gave, traffic, the review pill. */
function PartnerCard({
  partner,
  selected,
  onSelect,
}: {
  partner: Partner;
  selected: boolean;
  onSelect: (id: string) => void;
}) {
  return (
    <button
      type="button"
      aria-pressed={selected}
      data-partner={partner.id}
      className={cn(
        'flex w-full flex-col gap-2 rounded-lg border bg-surface px-3 py-2.5 text-left shadow-sm hover:border-line-2 focus-visible:outline-2 focus-visible:outline-accent',
        selected ? 'border-accent' : 'border-line',
      )}
      onClick={() => {
        onSelect(partner.id);
      }}
    >
      <span className="font-medium leading-snug">{partner.person.name}</span>
      <span className="text-[12px] text-fg-2">{partner.outlet}</span>
      <span className="text-[11.5px] text-fg-3">Gave: {gaveSummary(partner)}</span>
      {partner.traffic !== null ? (
        <span className="text-[11.5px] text-fg-3">{trafficText(partner)}</span>
      ) : null}
      {partner.access_proposal !== null ? <Pill variant="accent">Needs review</Pill> : null}
    </button>
  );
}

/** The board (mockup `cpPartners`): a column per stage, six stages and declined, with counts. */
export function PartnersBoard({
  partners,
  selectedId,
  onSelect,
}: {
  partners: readonly Partner[];
  selectedId: string | undefined;
  onSelect: (id: string) => void;
}) {
  return (
    <div className="-mx-1 overflow-x-auto">
      <div className="grid auto-cols-[minmax(190px,1fr)] grid-flow-col items-start gap-3.5 p-1">
        {groupByStage(partners).map((group) => (
          <section
            key={group.stage}
            aria-label={group.label}
            className="flex min-h-[90px] flex-col gap-2 rounded-[10px] p-1"
          >
            <h3 className="flex h-7.5 items-center gap-2 px-1.5 text-[13px] font-medium">
              {group.label}
              <span className="font-mono text-[11px] font-normal text-fg-3">
                {group.items.length}
              </span>
            </h3>
            {group.items.map((partner) => (
              <PartnerCard
                key={partner.id}
                partner={partner}
                selected={partner.id === selectedId}
                onSelect={onSelect}
              />
            ))}
          </section>
        ))}
      </div>
    </div>
  );
}
