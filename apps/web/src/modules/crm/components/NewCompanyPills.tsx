import { Button, Icon, Input, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { CircleUser, User } from 'lucide-react';
import { useId, useState, type ReactNode } from 'react';
import { usePeopleLookup } from '@/shell/sdk';
import type { Stage } from '../types';
import { DealPropertyPopover } from './pickers';
import { StageGlyph } from './StageGlyph';

const PILL = 'h-control-sm max-w-48 gap-1.5 rounded-full px-2.5 text-sm font-normal';

/** The signed-in person: their name shows on the Owner pill before the directory loads. */
export interface NewCompanyViewer {
  id: string;
  name: string;
}

export interface NewCompanyPillsProps {
  stages: readonly Pick<Stage, 'key' | 'name' | 'kind'>[];
  stage: string;
  onStage: (key: string) => void;
  ownerId: string | null;
  onOwner: (id: string | null) => void;
  viewer: NewCompanyViewer;
  /** The seats count as typed; empty when not given. */
  seats: string;
  onSeats: (seats: string) => void;
}

/** A stage's name before the pipeline has loaded: its key, capitalised ("inbound" is "Inbound"). */
export function stageNameOf(stages: readonly Pick<Stage, 'key' | 'name'>[], key: string): string {
  return stages.find((s) => s.key === key)?.name ?? key.charAt(0).toUpperCase() + key.slice(1);
}

/**
 * A pill button. It is an element, not a component: a popover trigger clones it and hands it
 * its ref, handlers and aria attributes.
 */
function pill({
  label,
  text,
  icon,
  empty = false,
  disabled = false,
}: {
  label: string;
  text: string;
  icon: ReactNode;
  empty?: boolean;
  disabled?: boolean;
}) {
  return (
    <Button
      size="sm"
      type="button"
      className={PILL}
      aria-label={`${label}: ${text}`}
      disabled={disabled}
    >
      {icon}
      <span className={empty ? 'truncate text-fg-2' : 'truncate'}>{text}</span>
    </Button>
  );
}

/** The seats count: a small number field in a popover; Enter closes it. */
function SeatsPill({ seats, onSeats }: { seats: string; onSeats: (seats: string) => void }) {
  const inputId = useId();
  const [open, setOpen] = useState(false);
  const text = seats === '' ? 'Seats' : `${seats} seats`;
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        render={
          <Button
            size="sm"
            type="button"
            className={PILL}
            aria-label={`Seats: ${seats === '' ? 'not set' : seats}`}
          />
        }
      >
        <Icon icon={User} size={14} className="text-fg-3" />
        <span className={seats === '' ? 'truncate text-fg-2' : 'truncate'}>{text}</span>
      </PopoverTrigger>
      <PopoverContent aria-label="Seats" className="w-56 gap-1.5 p-2" initialFocus={true}>
        <label htmlFor={inputId} className="text-xs text-fg-3">
          Number of seats
        </label>
        <Input
          id={inputId}
          type="number"
          min={1}
          value={seats}
          placeholder="50"
          onChange={(event) => {
            onSeats(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault();
              setOpen(false);
            }
          }}
        />
      </PopoverContent>
    </Popover>
  );
}

/**
 * The row of property pills of the compact New company window (Stage, Owner, Seats). A new
 * deal starts in an open stage (the API rejects Won and Lost), so the picker offers those only.
 */
export function NewCompanyPills({
  stages,
  stage,
  onStage,
  ownerId,
  onOwner,
  viewer,
  seats,
  onSeats,
}: NewCompanyPillsProps) {
  const { people } = usePeopleLookup([ownerId, viewer.id]);
  const current = stages.find((s) => s.key === stage);
  const stageName = stageNameOf(stages, stage);
  const ownerName =
    ownerId === null
      ? undefined
      : (people.get(ownerId)?.display_name ?? (ownerId === viewer.id ? viewer.name : undefined));
  return (
    <div
      role="group"
      aria-label="Company properties"
      className="flex flex-wrap items-start gap-1.5"
    >
      <DealPropertyPopover
        property="Stage"
        stages={stages.filter((s) => s.kind === 'open')}
        current={stage}
        onPick={onStage}
        side="top"
      >
        {pill({
          label: 'Stage',
          text: stageName,
          disabled: stages.length === 0,
          icon: (
            <span aria-hidden="true" className="inline-flex">
              <StageGlyph stage={stage} kind={current?.kind} name={current?.name} />
            </span>
          ),
        })}
      </DealPropertyPopover>
      <DealPropertyPopover
        property="Owner"
        ownerId={ownerId}
        knownPeople={[{ id: viewer.id }]}
        onPick={onOwner}
        side="top"
      >
        {pill({
          label: 'Owner',
          text: ownerId === null ? 'Owner' : (ownerName ?? 'Unknown person'),
          empty: ownerId === null,
          icon: <Icon icon={CircleUser} size={14} className="text-fg-3" />,
        })}
      </DealPropertyPopover>
      <SeatsPill seats={seats} onSeats={onSeats} />
    </div>
  );
}
