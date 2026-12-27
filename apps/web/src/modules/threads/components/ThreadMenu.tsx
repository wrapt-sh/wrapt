import {
  Button,
  Icon,
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import { Info, MoreHorizontal } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { clockTime } from '../format';
import { useInfoPanel } from '../hooks/use-info-panel';
import { useThreadActions } from '../hooks/use-thread-actions';
import { lifecycleActions } from '../permissions';
import type { Thread } from '../types';
import type { LifecycleDialogKind } from './LifecycleDialogs';

const LifecycleDialog = lazy(() => import('./LifecycleDialogs'));

const KEEP_AWAKE_HOURS = [1, 2, 4, 8] as const;

/**
 * The header's overflow menu (mockup `.tmenu`): Info first, then a separator and the lifecycle
 * actions the status and the viewer's role allow (D10, D12). Info needs no permission, so every
 * reader has the menu. Resume, Retry and Keep awake are PRD items the mockup does not show.
 */
export function ThreadMenu({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const actions = useThreadActions(thread);
  const [dialog, setDialog] = useState<LifecycleDialogKind | null>(null);
  const info = useInfoPanel();
  const allowed = lifecycleActions(thread, viewer);
  const has = (action: (typeof allowed)[number]) => allowed.includes(action);
  const disabled = actions.writeState.disabled;
  const awakeUntil = thread.keep_awake_until;
  const open = (kind: LifecycleDialogKind) => () => {
    setDialog(kind);
  };
  return (
    <>
      <Menu>
        <MenuTrigger render={<Button variant="ghost" size="icon-sm" aria-label="Thread actions" />}>
          <Icon icon={MoreHorizontal} />
        </MenuTrigger>
        <MenuContent align="end">
          <MenuItem onClick={info.toggle}>
            <Icon icon={Info} size={14} />
            {info.open ? 'Hide info' : 'Info'}
          </MenuItem>
          {allowed.length > 0 ? <MenuSeparator /> : null}
          {has('suspend') ? (
            <MenuItem disabled={disabled} onClick={actions.suspend}>
              Suspend
            </MenuItem>
          ) : null}
          {has('resume') ? (
            <MenuItem disabled={disabled} onClick={actions.resume}>
              Resume
            </MenuItem>
          ) : null}
          {has('retry') ? (
            <MenuItem disabled={disabled} onClick={actions.retry}>
              Retry
            </MenuItem>
          ) : null}
          {has('finish') ? (
            <MenuItem disabled={disabled} onClick={open('finish')}>
              Finish…
            </MenuItem>
          ) : null}
          {has('keepAwake') ? (
            <>
              <MenuSeparator />
              <MenuGroup>
                <MenuGroupLabel>
                  {awakeUntil ? `Keep awake until ${clockTime(awakeUntil)}` : 'Keep awake'}
                </MenuGroupLabel>
                {KEEP_AWAKE_HOURS.map((hours) => (
                  <MenuItem
                    key={hours}
                    disabled={disabled}
                    onClick={() => {
                      actions.keepAwake(hours);
                    }}
                  >
                    {`Keep awake for ${String(hours)} ${hours === 1 ? 'hour' : 'hours'}`}
                  </MenuItem>
                ))}
                {awakeUntil ? (
                  <MenuItem
                    disabled={disabled}
                    onClick={() => {
                      actions.keepAwake(null);
                    }}
                  >
                    Clear keep awake
                  </MenuItem>
                ) : null}
              </MenuGroup>
              <MenuSeparator />
            </>
          ) : null}
          {has('private') ? (
            <MenuItem
              disabled={disabled}
              onClick={() => {
                actions.setPrivate(!thread.private);
              }}
            >
              {thread.private ? 'Share with members' : 'Make private'}
            </MenuItem>
          ) : null}
          {has('handover') ? (
            <MenuItem disabled={disabled} onClick={open('handover')}>
              Hand over…
            </MenuItem>
          ) : null}
          {has('stop') ? (
            <MenuItem disabled={disabled} onClick={open('stop')} className="text-bad-ink">
              Stop
            </MenuItem>
          ) : null}
        </MenuContent>
      </Menu>
      {dialog ? (
        <Suspense fallback={null}>
          <LifecycleDialog
            kind={dialog}
            thread={thread}
            onClose={() => {
              setDialog(null);
            }}
          />
        </Suspense>
      ) : null}
    </>
  );
}
