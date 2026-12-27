import { Button, Icon } from '@wrapt/ui';
import { Check, Pause, Pencil, Play, type LucideIcon } from 'lucide-react';
import { ACTION_LABEL, lifecycleActions } from '../model';
import type { Campaign, LifecycleAction } from '../types';

/** The button labels of the page; the mockup's wording where it has one. */
const LABEL: Readonly<Record<LifecycleAction, string>> = {
  ...ACTION_LABEL,
  stop: 'Stop…',
  measure: 'Start measuring',
  reopen: 'Reopen',
};

const ICON: Partial<Record<LifecycleAction, LucideIcon>> = {
  launch: Play,
  pause: Pause,
  resume: Play,
  complete: Check,
};

/** Resume and Launch are the primary action of their status, as in the mockup. */
const PRIMARY: readonly LifecycleAction[] = ['launch', 'resume'];

/**
 * The lifecycle buttons the viewer may press now. `allowed_actions` carries state and role;
 * `editable` (plan R5) carries who may edit. Reopen is for admins and only the server offers it,
 * for a stopped campaign (ADR-0104): a closed campaign is read-only and offers no lifecycle
 * button. The server stays the authority: a 403 is shown as a read-only notice, whatever this
 * check said.
 */
export function visibleActions(
  campaign: Pick<Campaign, 'allowed_actions'>,
  editable: boolean,
  admin: boolean,
): LifecycleAction[] {
  return lifecycleActions(campaign).filter((a) => (a === 'reopen' ? admin : editable));
}

/**
 * The mockup's `.opts` row of `cpPage`: Edit, then the actions of the status. Stop, Pause and
 * Reopen open their dialogs; the others call the server at once.
 */
export function ActionBar({
  campaign,
  editable,
  admin,
  pending,
  onEdit,
  onAction,
}: {
  campaign: Campaign;
  editable: boolean;
  admin: boolean;
  pending: boolean;
  onEdit: () => void;
  onAction: (action: LifecycleAction) => void;
}) {
  const actions = visibleActions(campaign, editable, admin);
  if (!editable && actions.length === 0) return null;
  return (
    <div role="group" aria-label="Campaign actions" className="flex flex-wrap gap-2 pt-1">
      {editable ? (
        <Button onClick={onEdit}>
          <Icon icon={Pencil} size={14} />
          Edit
        </Button>
      ) : null}
      {actions.map((action) => {
        const glyph = ICON[action];
        return (
          <Button
            key={action}
            variant={PRIMARY.includes(action) ? 'primary' : 'default'}
            disabled={pending}
            onClick={() => {
              onAction(action);
            }}
          >
            {glyph ? <Icon icon={glyph} size={14} /> : null}
            {LABEL[action]}
          </Button>
        );
      })}
    </div>
  );
}
