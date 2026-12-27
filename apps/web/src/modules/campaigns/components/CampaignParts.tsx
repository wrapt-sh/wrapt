import { Avatar, Pill } from '@wrapt/ui';
import { statusLabel, typeLabel, TYPE_COLOR } from '../model';
import { statusVariant } from '../list-model';
import type { CampaignStatus, CampaignType, UserRef } from '../types';

/** The status pill of the mockup's `stPill`: tone dot and the label. */
export function StatusPill({ status }: { status: CampaignStatus }) {
  return <Pill variant={statusVariant(status)}>{statusLabel(status)}</Pill>;
}

/** The type chip of the mockup's `cpTyp`: a coloured square and the label (`.typ`). */
export function TypeChip({ type }: { type: CampaignType }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-[12px] whitespace-nowrap text-fg-2">
      <i
        aria-hidden="true"
        className="size-2 flex-none rounded-[2px]"
        style={{ background: TYPE_COLOR[type] }}
      />
      {typeLabel(type)}
    </span>
  );
}

/** An owner by avatar and name: never the id. */
export function OwnerCell({ owner }: { owner: UserRef }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <Avatar name={owner.name} seed={owner.id} />
      <span className="whitespace-nowrap">{owner.name}</span>
    </span>
  );
}
