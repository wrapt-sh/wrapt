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
import { useId, useState, type ReactNode } from 'react';
import { StateBadge } from './PluginDrawer';
import type { PluginRow } from './model';

/** A plugin shown in a dialog list; `state` is null for one the list does not hold. */
export interface ListedPlugin {
  id: string;
  name: string;
  state: PluginRow['state'] | null;
}

const plural = (n: number, word: string) => `${String(n)} ${word}${n === 1 ? '' : 's'}`;

/** "A", "A and B", "A, B and C". */
export function joinNames(names: readonly string[]): string {
  if (names.length <= 1) return names.join('');
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1] ?? ''}`;
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-1.5">
      <h3 className="text-sm font-medium text-fg-3">{title}</h3>
      {children}
    </section>
  );
}

export interface ChainDialogProps {
  action: 'disable' | 'remove';
  foundation: Pick<PluginRow, 'id' | 'name' | 'state'>;
  /** The enabled plugins that stop with it: exactly what the request will carry as `expected`. */
  dependents: readonly ListedPlugin[];
  /** Enabled plugins that use it when installed: they keep working with less. */
  lessCapable: readonly ListedPlugin[];
  /** Said above the list, e.g. that the list changed while the person was looking. */
  notice: string | null;
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}

/**
 * Disable or Remove of a foundation that has enabled dependents: what stops together, what keeps
 * working with less, and a confirmation that gates the button. The parent remounts it (a new `key`)
 * when the list changes, so the confirmation is asked again.
 */
export function ChainDialog({
  action,
  foundation,
  dependents,
  lessCapable,
  notice,
  busy,
  onConfirm,
  onClose,
}: ChainDialogProps) {
  const [ok, setOk] = useState(false);
  const checkId = useId();
  const n = dependents.length;
  const total = n + 1;
  const remove = action === 'remove';
  const title = remove
    ? `Remove ${foundation.name} and switch off ${plural(n, 'plugin')} that ${n === 1 ? 'needs' : 'need'} it?`
    : `Switch off ${foundation.name} and ${plural(n, 'plugin')} that ${n === 1 ? 'needs' : 'need'} it?`;
  const note = remove
    ? `${foundation.name} goes to maintenance: hidden and stopped, data kept. The plugins that need it are switched off, not removed.`
    : 'They stop for everyone: screens, API, tools and jobs. All data is kept.';
  const go = remove
    ? `Remove and switch off ${String(total)}`
    : `Switch off ${plural(total, 'plugin')}`;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{note}</DialogDescription>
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
          <Group title="Switched off together">
            <ul className="flex flex-col gap-1.5">
              {[foundation, ...dependents].map((p) => (
                <li key={p.id} className="flex items-center gap-2 text-md">
                  <span className="min-w-0 grow">{p.name}</span>
                  {p.state && <StateBadge state={p.state} />}
                </li>
              ))}
            </ul>
          </Group>
          {lessCapable.length > 0 && (
            <Group title="Keep working with less">
              <ul className="flex flex-col gap-1.5">
                {lessCapable.map((p) => (
                  <li key={p.id} className="text-md">
                    <span className="font-medium">{p.name}</span>
                    <br />
                    <span className="text-sm text-fg-3">
                      Works without {foundation.name}, with fewer features, until it is back.
                    </span>
                  </li>
                ))}
              </ul>
            </Group>
          )}
          <div className="flex items-center gap-2 text-md">
            <Checkbox
              aria-labelledby={checkId}
              checked={ok}
              onCheckedChange={(next) => {
                setOk(next);
              }}
            />
            <span id={checkId}>
              I understand that {plural(total, 'plugin')} stop{total === 1 ? 's' : ''} for everyone
            </span>
          </div>
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={!ok || busy} onClick={onConfirm}>
            {go}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export interface NeedsDialogProps {
  plugin: Pick<PluginRow, 'id' | 'name'>;
  /** The not-enabled plugins it needs, requirements first: exactly what `with_requirements` carries. */
  requirements: readonly ListedPlugin[];
  notice: string | null;
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}

/** Enable of a plugin whose requirements are off: switch them on together, after one question. */
export function NeedsDialog({
  plugin,
  requirements,
  notice,
  busy,
  onConfirm,
  onClose,
}: NeedsDialogProps) {
  const names = requirements.map((r) => r.name);
  const one = names.length === 1;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {plugin.name} needs {joinNames(names)}
          </DialogTitle>
          <DialogDescription>
            {joinNames(names)} {one ? 'is' : 'are'} off. Switch {one ? 'both' : 'all'} on?
          </DialogDescription>
        </DialogHeader>
        {notice !== null && (
          <DialogBody>
            <p
              role="alert"
              className="rounded-md border border-line-2 bg-sunken px-3 py-2.5 text-md text-bad-ink"
            >
              {notice}
            </p>
          </DialogBody>
        )}
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={busy} onClick={onConfirm}>
            Enable {joinNames([...names, plugin.name])}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
