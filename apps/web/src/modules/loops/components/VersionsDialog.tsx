import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { classLabel, fmtDate, policySentence, toolName, triggersText } from '../format';
import { versionQuery, versionsQuery } from '../requests';
import type { VersionSummary } from '../types';

const STATE = { draft: 'Draft', published: 'Published', superseded: 'Replaced' } as const;

/** One version, read-only (`GET /versions/{n}`): its instructions and what it reads and writes. */
function VersionView({
  loopKey,
  version,
  onBack,
}: {
  loopKey: string;
  version: number;
  onBack: () => void;
}) {
  const query = useQuery(versionQuery(loopKey, version));
  const def = query.data?.definition;
  return (
    <div className="flex flex-col gap-3">
      <div>
        <Button size="sm" variant="ghost" onClick={onBack}>
          Back to versions
        </Button>
      </div>
      {query.isPending && (
        <div
          role="status"
          aria-label="Loading version"
          className="h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
        />
      )}
      {query.isError && <p role="alert">Could not load this version.</p>}
      {def && (
        <>
          <h3 className="text-md font-semibold">{`Version ${String(version)}`}</h3>
          <pre
            aria-label="Instructions of this version"
            className="max-h-48 overflow-y-auto rounded-sm bg-sunken px-2.5 py-2 font-sans text-md whitespace-pre-wrap"
          >
            {def.instructions ?? ''}
          </pre>
          <dl className="grid grid-cols-[100px_minmax(0,1fr)] gap-x-3.5 gap-y-2 text-[12.5px]">
            <dt className="text-fg-3">Runs</dt>
            <dd>{triggersText(def.triggers)}</dd>
            <dt className="text-fg-3">Writes</dt>
            <dd>{(def.writes ?? []).map(toolName).join(', ') || 'Nothing'}</dd>
            <dt className="text-fg-3">Results</dt>
            <dd>{policySentence(def.output ?? { policy: 'review' })}</dd>
          </dl>
        </>
      )}
    </div>
  );
}

function Row({ item, onOpen }: { item: VersionSummary; onOpen: () => void }) {
  return (
    <li className="flex items-center gap-3 border-b border-line py-2 last:border-b-0">
      <span className="w-10 font-medium">{`v${String(item.version)}`}</span>
      <Pill
        variant={item.state === 'published' ? 'run' : item.state === 'draft' ? 'draft' : 'done'}
      >
        {STATE[item.state]}
      </Pill>
      <span className="min-w-0 flex-1 text-sm text-fg-2">
        {item.published_at
          ? `Published ${fmtDate(item.published_at)}`
          : `Created ${fmtDate(item.created_at)}`}
        {' · '}
        {classLabel(item.class)}
      </span>
      <Button size="sm" onClick={onOpen} aria-label={`View version ${String(item.version)}`}>
        View
      </Button>
    </li>
  );
}

/** *Versions* (D7a): the loop's versions, newest first, and one shown read-only. */
export default function VersionsDialog({
  loopKey,
  name,
  onClose,
}: {
  loopKey: string;
  name: string;
  onClose: () => void;
}) {
  const list = useQuery(versionsQuery(loopKey));
  const [open, setOpen] = useState<number | null>(null);
  const items = [...(list.data?.items ?? [])].sort((a, b) => b.version - a.version);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Versions</DialogTitle>
          <DialogDescription>{name}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {open !== null ? (
            <VersionView
              loopKey={loopKey}
              version={open}
              onBack={() => {
                setOpen(null);
              }}
            />
          ) : (
            <>
              {list.isPending && (
                <div
                  role="status"
                  aria-label="Loading versions"
                  className="h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
                />
              )}
              {list.isError && <p role="alert">Could not load the versions.</p>}
              <ul aria-label="Versions">
                {items.map((item) => (
                  <Row
                    key={item.version}
                    item={item}
                    onOpen={() => {
                      setOpen(item.version);
                    }}
                  />
                ))}
              </ul>
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
