import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useId, useState, type ReactNode } from 'react';
import type { PluginErrorMessage } from './errors';
import type { PluginRow } from './model';

export interface PurgeDialogProps {
  plugin: Pick<PluginRow, 'id' | 'name'>;
  busy: boolean;
  /** Offline or read-only maintenance: the purge cannot be sent. */
  writeOff?: boolean;
  /** The refusal of the last attempt: every blocker is listed, not only the first. */
  error: PluginErrorMessage | null;
  /** The step-up prompt, when the attempt needed a recent sign-in. */
  prompt: ReactNode;
  /** What the purge deletes and what stays; drawn at the top of the body. */
  counts?: ReactNode;
  onPurge: (confirm: string) => void;
  onClose: () => void;
}

/** Purge deletes the plugin's data for good: the person types its id first. */
export function PurgeDialog({
  plugin,
  busy,
  writeOff = false,
  error,
  prompt,
  counts,
  onPurge,
  onClose,
}: PurgeDialogProps) {
  const [typed, setTyped] = useState('');
  const inputId = useId();
  const matches = typed === plugin.id;
  const submit = () => {
    if (matches && !busy && !writeOff) onPurge(typed);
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
          <DialogTitle>Purge {plugin.name}?</DialogTitle>
          <DialogDescription>
            This deletes the plugin&apos;s data. It cannot be undone.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {counts}
          {prompt}
          {error && (
            <div
              role="alert"
              className="flex flex-col gap-1 rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-md"
            >
              <p className="font-medium text-bad-ink">
                {error.uncertain ? 'We could not confirm the result.' : 'Nothing was purged.'}
              </p>
              {error.uncertain ? (
                <p className="text-fg-2">
                  The purge may have gone through; the list is being refreshed.
                </p>
              ) : error.blockers.length > 0 ? (
                <ul className="list-disc pl-5 text-fg-2">
                  {error.blockers.map((line) => (
                    <li key={line}>{line}</li>
                  ))}
                </ul>
              ) : (
                <p className="text-fg-2">{error.detail}</p>
              )}
            </div>
          )}
          <div className="flex flex-col gap-1.5">
            <label htmlFor={inputId} className="text-sm font-medium text-fg-2">
              Type <span className="font-mono">{plugin.id}</span> to confirm
            </label>
            <Input
              id={inputId}
              className="font-mono"
              autoComplete="off"
              spellCheck={false}
              placeholder={plugin.id}
              value={typed}
              onChange={(event) => {
                setTyped(event.target.value);
              }}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault();
                  submit();
                }
              }}
            />
          </div>
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button
            className="border-bad bg-bad text-on-primary hover:border-bad hover:bg-bad"
            disabled={!matches || busy || writeOff}
            onClick={submit}
          >
            Purge data
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
