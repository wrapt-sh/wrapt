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
import { usePluginEnabled } from '@/shell/sdk';
import {
  allowedToolNames,
  classLabel,
  dataClassName,
  integrationName,
  policySentence,
  runsOn,
  toolName,
} from '../format';
import type { LoopWrites } from '../hooks/useLoopWrites';
import { accessQuery } from '../requests';
import type { LoopDefinition } from '../types';

const TASKS = {
  suggest: 'Suggests tasks; a person accepts them',
  create: 'Creates tasks directly',
} as const;

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <>
      <dt className="text-fg-3">{label}</dt>
      <dd className="min-w-0">{children}</dd>
    </>
  );
}

/**
 * *Review access* (FR-06, D7a): what the version will be allowed to do, read from
 * `GET /loops/{key}/access`; confirming sends `:publish {access_digest}` with the digest on screen.
 * A 409 `access_changed` reloads the access and asks again.
 */
export default function AccessDialog({
  loopKey,
  name,
  versionLabel,
  firstPublish,
  definition,
  writes,
  onClose,
}: {
  loopKey: string;
  name: string;
  versionLabel: string;
  firstPublish: boolean;
  definition: LoopDefinition | undefined;
  writes: LoopWrites;
  onClose: () => void;
}) {
  const access = useQuery(accessQuery(loopKey));
  const tasksOn = usePluginEnabled('tasks');
  const [changed, setChanged] = useState(false);
  const [busy, setBusy] = useState(false);
  const data = access.data;
  const internet = data?.reads.internet?.search === true || data?.reads.internet?.fetch === true;
  const integrations = (data?.reads.integrations ?? []).map(integrationName);
  const tools = allowedToolNames(data?.allowed_tools ?? []);

  const confirm = async (): Promise<void> => {
    if (!data) return;
    setBusy(true);
    const result = await writes.publish(data.digest);
    setBusy(false);
    if (result === 'access_changed') {
      setChanged(true);
      await access.refetch();
    } else {
      onClose();
    }
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Review access</DialogTitle>
          <DialogDescription>
            {name}, {versionLabel}. Check what it is allowed to do before it runs.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {changed && (
            <p
              role="alert"
              className="rounded-[7px] border border-warn px-2.5 py-1.75 text-[12.5px]"
            >
              What this loop can use changed since you opened this. Review it again.
            </p>
          )}
          {access.isPending && (
            <div
              role="status"
              aria-label="Loading access"
              className="h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
            />
          )}
          {access.isError && <p role="alert">Could not load what this loop can use.</p>}
          {data && (
            <dl className="grid grid-cols-[110px_minmax(0,1fr)] gap-x-3.5 gap-y-2.5 text-[12.5px]">
              <Row label="Company data">
                <span className="flex flex-col gap-1.5">
                  <span>Everything you can read</span>
                  {data.classes.length > 0 ? (
                    <span aria-label="Data classes a run holds" className="flex flex-wrap gap-1.5">
                      {data.classes.map((c) => (
                        <Pill key={c}>{dataClassName(c)}</Pill>
                      ))}
                    </span>
                  ) : null}
                  {data.classes.length === 0 && internet ? (
                    <span className="text-fg-3">No restricted data while the open web is on.</span>
                  ) : null}
                </span>
              </Row>
              <Row label="Open web">{internet ? 'Yes' : 'No'}</Row>
              {integrations.length > 0 ? (
                <Row label="Integrations">
                  <span className="flex flex-wrap gap-1.5">
                    {integrations.map((tag) => (
                      <Pill key={tag}>{tag}</Pill>
                    ))}
                  </span>
                </Row>
              ) : null}
              <Row label="Writes">
                {data.writes.length === 0 ? (
                  <span className="text-fg-3">Nothing</span>
                ) : (
                  data.writes.map(toolName).join(', ')
                )}
              </Row>
              <Row label="Allowed tools">
                {tools.length === 0 ? <span className="text-fg-3">None</span> : tools.join(', ')}
              </Row>
              <Row label="Results">
                {policySentence(definition?.output ?? { policy: 'review' })}
              </Row>
              {tasksOn ? <Row label="Tasks">{TASKS[data.task_mode]}</Row> : null}
              <Row label="Runs on">
                {classLabel(data.class)}: {runsOn(data.class)}
              </Row>
            </dl>
          )}
          {firstPublish && <p className="text-sm text-fg-2">Publishing activates the loop.</p>}
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" disabled={!data || busy} onClick={() => void confirm()}>
            {`Publish ${versionLabel}`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
