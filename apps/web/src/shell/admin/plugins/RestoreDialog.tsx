import {
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useState } from 'react';
import { joinNames, type ListedPlugin } from './ChainDialog';
import { restoreRows, type RestoreCandidate } from './chain';
import type { PluginRow } from './model';

export interface RestoreDialogProps {
  foundation: Pick<PluginRow, 'id' | 'name'>;
  /** The plugins its earlier switch-off took down, each with what else of theirs is off. */
  candidates: readonly RestoreCandidate[];
  /** Its own not-enabled requirements, switched on first; empty for most. */
  requirements: readonly ListedPlugin[];
  notice: string | null;
  busy: boolean;
  /** The ids to bring back, which is what `restore` carries. */
  onConfirm: (restore: string[]) => void;
  onClose: () => void;
}

/**
 * Enable of a foundation that switched plugins off with it: choose which come back. A plugin whose
 * requirements are off or not coming back is unticked and disabled, with the reason; each box
 * shows what is sent.
 */
export function RestoreDialog({
  foundation,
  candidates,
  requirements,
  notice,
  busy,
  onConfirm,
  onClose,
}: RestoreDialogProps) {
  const [ticked, setTicked] = useState<ReadonlySet<string>>(
    () => new Set(candidates.filter((c) => c.blockedBy.length === 0).map((c) => c.plugin.id)),
  );
  const { chosen, rows } = restoreRows(candidates, ticked);
  const n = candidates.length;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Switch on {foundation.name}</DialogTitle>
          <DialogDescription>
            {String(n)} {n === 1 ? 'plugin was' : 'plugins were'} switched off with{' '}
            {foundation.name}. Choose which to switch back on.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {notice !== null && (
            <p
              role="alert"
              className="rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-md text-bad-ink"
            >
              {notice}
            </p>
          )}
          {requirements.length > 0 && (
            <p className="text-md text-fg-2">
              {foundation.name} needs {joinNames(requirements.map((r) => r.name))}, which will be
              switched on first.
            </p>
          )}
          <section aria-label="Also switch these back on" className="flex flex-col gap-2">
            <h3 className="text-sm font-medium text-fg-3">Also switch these back on</h3>
            <ul className="flex flex-col gap-2">
              {rows.map(({ plugin, checked, needs }) => {
                const labelId = `restore-${plugin.id}`;
                return (
                  <li key={plugin.id} className="flex flex-wrap items-center gap-2 text-md">
                    <Checkbox
                      aria-labelledby={labelId}
                      disabled={needs.length > 0}
                      checked={checked}
                      onCheckedChange={(next) => {
                        setTicked((prev) => {
                          const out = new Set(prev);
                          if (next) out.add(plugin.id);
                          else out.delete(plugin.id);
                          return out;
                        });
                      }}
                    />
                    <span id={labelId}>{plugin.name}</span>
                    {needs.length > 0 && (
                      <span className="text-sm text-fg-3">
                        Needs {joinNames(needs.map((b) => b.name))}, which{' '}
                        {needs.length > 1 ? 'are' : 'is'} off
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          </section>
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button
            variant="primary"
            disabled={busy}
            onClick={() => {
              onConfirm(chosen);
            }}
          >
            {chosen.length > 0
              ? `Switch on ${foundation.name} and ${String(chosen.length)} ${chosen.length === 1 ? 'plugin' : 'plugins'}`
              : `Switch on ${foundation.name}`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
