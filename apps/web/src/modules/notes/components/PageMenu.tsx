import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import type { ReactElement } from 'react';
import type { AgentPolicy } from '../types';

export type PageAction =
  | 'new-subpage'
  | 'rename'
  | 'icon'
  | 'move'
  | 'trash'
  | 'share'
  | 'copy-link'
  | 'export'
  | 'agent-edits';

export const POLICY_LABEL: Record<AgentPolicy, string> = {
  direct: 'Direct',
  review: 'Review',
  read_only: 'Read-only',
};

/**
 * The page menu's popup (Base UI Menu), loaded on first use (WK2b D14): the tree menu's items and
 * the page's agent policy. `null` policy means "inherit"; the effective policy is shown.
 */
export default function PageMenu({
  trigger,
  writable,
  movable,
  disabledReason,
  policy,
  effective,
  inherited,
  onAction,
  onPolicy,
  onClose,
}: {
  trigger: ReactElement;
  writable: boolean;
  /** The page's place and agent policy; null without a role in its space (NTS-FR-91). */
  movable: boolean | null;
  disabledReason: string | null;
  policy: AgentPolicy | null;
  effective: AgentPolicy;
  /** What the page gets when it inherits: the space's policy. */
  inherited: AgentPolicy;
  onAction: (action: PageAction) => void;
  onPolicy: (policy: AgentPolicy | null) => void;
  onClose: () => void;
}) {
  const read = (action: PageAction, label: string) => (
    <MenuItem
      onClick={() => {
        onAction(action);
      }}
    >
      {label}
    </MenuItem>
  );
  const item = (action: PageAction, label: string, allowed = writable) => (
    <MenuItem
      disabled={!allowed}
      onClick={() => {
        onAction(action);
      }}
    >
      {label}
    </MenuItem>
  );
  return (
    <Menu
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <MenuTrigger render={trigger} />
      <MenuContent align="end" finalFocus={false}>
        {item('new-subpage', 'New subpage')}
        {item('rename', 'Rename')}
        {item('icon', 'Change icon')}
        {movable !== null && (
          <>
            {item('move', 'Move to…', movable)}
            {item('trash', 'Move to trash', movable)}
          </>
        )}
        <MenuSeparator />
        {read('share', 'Share…')}
        {read('copy-link', 'Copy link')}
        {read('export', 'Export Markdown')}
        {read('agent-edits', 'Agent edits')}
        <MenuSeparator />
        <MenuGroup>
          <MenuGroupLabel>Agent policy</MenuGroupLabel>
          <MenuRadioGroup
            value={policy ?? 'inherit'}
            onValueChange={(value) => {
              onPolicy(value === 'inherit' ? null : (value as AgentPolicy));
            }}
          >
            <MenuRadioItem closeOnClick value="inherit" disabled={movable !== true}>
              {`Inherit (${POLICY_LABEL[inherited]})`}
            </MenuRadioItem>
            <MenuRadioItem closeOnClick value="direct" disabled={movable !== true}>
              Direct
            </MenuRadioItem>
            <MenuRadioItem closeOnClick value="review" disabled={movable !== true}>
              Review
            </MenuRadioItem>
            <MenuRadioItem closeOnClick value="read_only" disabled={movable !== true}>
              Read-only
            </MenuRadioItem>
          </MenuRadioGroup>
          <p className="px-2 py-1 text-sm text-fg-2">{`Effective: ${POLICY_LABEL[effective]}`}</p>
        </MenuGroup>
        {disabledReason && <p className="px-2 py-1 text-sm text-fg-2">{disabledReason}</p>}
      </MenuContent>
    </Menu>
  );
}
