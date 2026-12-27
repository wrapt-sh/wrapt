import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useId, useRef, useState } from 'react';
import type { Stage } from '../types';
import { NamedChip } from './NamedChip';
import { NewCompanyPills, stageNameOf, type NewCompanyViewer } from './NewCompanyPills';

/** What the person filled in; the host builds the create body from it. */
export interface NewCompanyValues {
  name: string;
  website: string;
  /** The seats count as typed; empty when not given. */
  seats: string;
  /** The stage key. */
  stage: string;
  /** `null` is "Unassigned". */
  ownerId: string | null;
}

export interface NewCompanyDialogViewProps {
  /** The pipeline's stages in order; empty while they load (the stage pill is then disabled). */
  stages: readonly Pick<Stage, 'key' | 'name' | 'kind'>[];
  /** The stage the company lands in unless another is picked. */
  initialStage: string;
  viewer: NewCompanyViewer;
  /** A company that already has the typed website. */
  existing?: { key: string; name?: string } | undefined;
  /** A refusal or a missing name, shown under the pills. */
  problem?: string | undefined;
  pending?: boolean | undefined;
  /** The website text changed (the host runs its duplicate check). */
  onWebsiteChange?: ((website: string) => void) | undefined;
  onSubmit: (values: NewCompanyValues) => void;
  /** The person asked to open the existing company. */
  onOpenExisting: (key: string) => void;
  onClose: () => void;
}

/**
 * The compact New company window (mockup MODALS `company`, like New task): a large borderless
 * name, a one-line website, a quiet hint, the "Already in the CRM" answer and a row of property
 * pills. Enter in the name submits.
 */
export function NewCompanyDialogView({
  stages,
  initialStage,
  viewer,
  existing,
  problem,
  pending = false,
  onWebsiteChange,
  onSubmit,
  onOpenExisting,
  onClose,
}: NewCompanyDialogViewProps) {
  const id = useId();
  const nameInput = useRef<HTMLInputElement>(null);
  const [name, setName] = useState('');
  const [website, setWebsite] = useState('');
  const [seats, setSeats] = useState('');
  const [stage, setStage] = useState(initialStage);
  const [ownerId, setOwnerId] = useState<string | null>(viewer.id);
  const stageName = stageNameOf(stages, stage);

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        initialFocus={nameInput}
        className="@min-[600px]:w-[min(35rem,calc(100%-2rem))]"
      >
        <DialogHeader className="px-4 pt-3 pr-12">
          <DialogTitle className="text-md font-medium">New company</DialogTitle>
        </DialogHeader>
        <form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            onSubmit({ name, website, seats, stage, ownerId });
          }}
        >
          <DialogBody className="gap-1 px-4 py-3">
            <input
              ref={nameInput}
              id={`${id}-name`}
              maxLength={200}
              aria-label="Company name"
              placeholder="Company name"
              autoComplete="off"
              value={name}
              className="h-9 w-full border-0 bg-transparent p-0 text-xl font-semibold text-fg outline-offset-4 focus-visible:outline-2 focus-visible:outline-accent placeholder:text-fg-3"
              onChange={(event) => {
                setName(event.target.value);
              }}
            />
            <input
              id={`${id}-site`}
              aria-label="Website"
              placeholder="Website, e.g. example.com"
              autoComplete="off"
              value={website}
              className="w-full border-0 bg-transparent py-1 text-md text-fg outline-offset-4 focus-visible:outline-2 focus-visible:outline-accent placeholder:text-fg-3"
              onChange={(event) => {
                setWebsite(event.target.value);
                onWebsiteChange?.(event.target.value);
              }}
            />
            <p className="mb-2 text-xs text-fg-3">
              Lands in {stageName}. Web and product signals attach automatically once its domain is
              known.
            </p>
            {existing ? (
              <p
                role="status"
                className="mb-1 flex flex-wrap items-center gap-2 rounded-sm bg-sunken px-2.5 py-1.5 text-sm"
              >
                <span>Already in the CRM as</span>
                <NamedChip
                  refId={existing.key}
                  {...(existing.name === undefined ? {} : { title: existing.name })}
                />
                <Button
                  size="sm"
                  type="button"
                  onClick={() => {
                    onOpenExisting(existing.key);
                  }}
                >
                  Open
                </Button>
              </p>
            ) : null}
            <NewCompanyPills
              stages={stages}
              stage={stage}
              onStage={setStage}
              ownerId={ownerId}
              onOwner={setOwnerId}
              viewer={viewer}
              seats={seats}
              onSeats={setSeats}
            />
            {problem ? (
              <p role="alert" className="mt-1 text-sm text-bad-ink">
                {problem}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter className="items-center justify-end gap-2 px-4 pt-2.5 pb-3">
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={pending}>
              Add company
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
