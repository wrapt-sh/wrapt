import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import {
  Menu,
  MenuContent,
  MenuItem,
  MenuSeparator,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
  type KanbanItemContextMenu,
} from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import {
  ArrowDown,
  ArrowUp,
  Building2,
  Copy,
  ExternalLink,
  Maximize2,
  PanelRight,
} from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { notify, usePluginEnabled, useWriteState } from '@/shell/sdk';
import { completeNextAction, invalidateCrm, setNextAction } from '../api';
import {
  copyAsHtmlLink,
  copyAsLink,
  copyCompanyName,
  copyKey,
  dealUrl,
  writeClipboard,
} from '../model/copy';
import { DEAL_SHORTCUTS } from '../model/deal-shortcuts';
import type { DealCard, Stage } from '../types';
import {
  DEAL_PROPERTY_ICONS,
  dealPropertyLabel,
  NextActionPicker,
  OwnerPicker,
  StagePicker,
  type DealProperty,
  type NextActionChoice,
} from './pickers';

/** The order group: shown only in a column that can be reordered (an open stage, writes on). */
export interface DealOrderControls {
  canMoveUp: boolean;
  canMoveDown: boolean;
  onMoveUp: () => void;
  onMoveDown: () => void;
}

export interface DealContextMenuProps {
  card: DealCard;
  /** The open state and anchor from the Kanban slot. */
  menu: Pick<KanbanItemContextMenu, 'open' | 'onOpenChange' | 'anchor'>;
  /** The pipeline's stages in order. */
  stages: readonly Pick<Stage, 'key' | 'name' | 'kind'>[];
  /** Opens the deal's peek. */
  onOpen: (card: DealCard) => void;
  /** Moves the deal to a stage; the Board asks for a reason or a next action when it needs one. */
  onStage: (card: DealCard, stageKey: string) => void;
  /** Changes the owner; `null` is "Unassigned". */
  onOwner: (card: DealCard, ownerId: string | null) => void;
  /** Called after "Mark done" succeeded: the Board offers the next action (CRM-FR-17). */
  onNextActionDone?: ((card: DealCard) => void) | undefined;
  /** Move up and Move down; omitted where the column cannot be reordered. */
  order?: DealOrderControls | undefined;
}

const SHORTCUT_OF: Record<Exclude<DealProperty, 'Company'>, string> = {
  Stage: DEAL_SHORTCUTS.stage.hint,
  Owner: DEAL_SHORTCUTS.owner.hint,
  NextAction: DEAL_SHORTCUTS.nextAction.hint,
};

/**
 * The deal context menu of board cards (right-click, ContextMenu, Shift+F10). Only the open menu
 * mounts its hooks: a board shows hundreds of cards, and a closed one costs one state hook.
 */
export function DealContextMenu(props: DealContextMenuProps) {
  const [announcement, setAnnouncement] = useState({ text: '', revision: 0 });
  const [touched, setTouched] = useState(false);
  if (props.menu.open && !touched) setTouched(true);
  return (
    <>
      {props.menu.open && (
        <DealContextMenuBody
          {...props}
          onAnnounce={(text) => {
            setAnnouncement((previous) => ({ text, revision: previous.revision + 1 }));
          }}
        />
      )}
      {touched && (
        <p role="status" aria-live="polite" className="sr-only">
          <span key={announcement.revision}>{announcement.text}</span>
        </p>
      )}
    </>
  );
}

function PropertySub({
  property,
  disabled,
  closeMenu,
  children,
}: {
  property: Exclude<DealProperty, 'Company'>;
  disabled: boolean;
  closeMenu: () => void;
  children: (common: { focusOnOpen: true; onBack: () => void; done: () => void }) => ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const label = dealPropertyLabel(property);
  return (
    <MenuSub open={open} onOpenChange={setOpen}>
      <MenuSubTrigger
        icon={DEAL_PROPERTY_ICONS[property]}
        aria-haspopup="dialog"
        hint={SHORTCUT_OF[property]}
        disabled={disabled}
      >
        {label}
      </MenuSubTrigger>
      {/* A filter field and a list box are not menu items: the popup is a dialog, not a menu. */}
      <MenuSubContent role="dialog" aria-label={label} className="w-56 p-0">
        {children({
          focusOnOpen: true,
          onBack: () => {
            setOpen(false);
          },
          done: closeMenu,
        })}
      </MenuSubContent>
    </MenuSub>
  );
}

function DealContextMenuBody({
  card,
  menu,
  stages,
  onOpen,
  onStage,
  onOwner,
  onNextActionDone,
  order,
  onAnnounce,
}: DealContextMenuProps & { onAnnounce: (text: string) => void }) {
  const write = useWriteState();
  // The next action is a Tasks task: Tasks off, no entry for it (PL7).
  const tasks = usePluginEnabled('tasks');
  const url = dealUrl(card.deal, window.location.origin);
  const isOpen = card.status === 'open';
  const closeMenu = () => {
    menu.onOpenChange(false);
  };
  const copy = async (what: string, text: string, html?: string) => {
    const result = await writeClipboard(text, html);
    onAnnounce(result === 'Copied' ? `Copied ${what}` : result);
  };
  const applyNextAction = (choice: NextActionChoice | 'done') => {
    const refs = [card.deal, card.company];
    const run =
      choice === 'done'
        ? card.next_action
          ? completeNextAction(card.next_action.task_key, card.deal)
          : Promise.resolve()
        : setNextAction(card.deal, {
            kind: choice.kind,
            due: choice.due,
            request_id: newIdempotencyKey(),
          });
    void Promise.resolve(run)
      .then(() => invalidateCrm(refs))
      .then(() => {
        if (choice === 'done') onNextActionDone?.(card);
      })
      .catch((error: unknown) => {
        notify({
          title: `Could not change the next action of ${card.company_name}`,
          description: toApiError(error).message,
        });
      });
  };
  return (
    <Menu open onOpenChange={menu.onOpenChange}>
      <MenuContent
        aria-label={`${card.company_name} actions`}
        className="min-w-56"
        {...(menu.anchor ? { anchor: menu.anchor } : {})}
      >
        <PropertySub property="Stage" disabled={write.disabled} closeMenu={closeMenu}>
          {({ done, ...common }) => (
            <StagePicker
              stages={stages}
              current={card.stage}
              {...common}
              onPick={(stageKey) => {
                onStage(card, stageKey);
                done();
              }}
            />
          )}
        </PropertySub>
        <PropertySub property="Owner" disabled={write.disabled} closeMenu={closeMenu}>
          {({ done, ...common }) => (
            <OwnerPicker
              ownerId={card.owner_id}
              knownPeople={card.owner_id ? [{ id: card.owner_id }] : []}
              {...common}
              onPick={(id) => {
                onOwner(card, id);
                done();
              }}
            />
          )}
        </PropertySub>
        {tasks && (
          <PropertySub
            property="NextAction"
            disabled={write.disabled || !isOpen}
            closeMenu={closeMenu}
          >
            {({ done, ...common }) => (
              <NextActionPicker
                hasCurrent={card.next_action != null}
                {...common}
                onPick={(choice) => {
                  applyNextAction(choice);
                  done();
                }}
              />
            )}
          </PropertySub>
        )}
        <MenuSeparator />
        <MenuItem
          icon={PanelRight}
          hint={DEAL_SHORTCUTS.open.hint}
          onClick={() => {
            onOpen(card);
          }}
        >
          Open
        </MenuItem>
        <MenuItem
          icon={Maximize2}
          hint={DEAL_SHORTCUTS.openFullPage.hint}
          render={<Link to="/crm/deals/$key" params={{ key: card.deal }} />}
        >
          Open full page
        </MenuItem>
        <MenuItem
          icon={ExternalLink}
          render={
            <Link
              to="/crm/deals/$key"
              params={{ key: card.deal }}
              target="_blank"
              rel="noopener noreferrer"
            />
          }
        >
          Open in a new tab
        </MenuItem>
        <MenuSeparator />
        <MenuItem
          icon={Building2}
          render={<Link to="/crm/companies/$key" params={{ key: card.company }} />}
        >
          Open company
        </MenuItem>
        <MenuSub>
          <MenuSubTrigger icon={Copy}>Copy</MenuSubTrigger>
          <MenuSubContent>
            <MenuItem
              hint={DEAL_SHORTCUTS.copyKey.hint}
              onClick={() => {
                void copy('key', copyKey(card));
              }}
            >
              Copy key
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copy('URL', url);
              }}
            >
              Copy URL
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copy('company name', copyCompanyName(card));
              }}
            >
              Copy company name
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copy('as link', copyAsLink(card, url), copyAsHtmlLink(card, url));
              }}
            >
              Copy as link
            </MenuItem>
          </MenuSubContent>
        </MenuSub>
        {order && (
          <>
            <MenuSeparator />
            <MenuItem icon={ArrowUp} disabled={!order.canMoveUp} onClick={order.onMoveUp}>
              Move up
            </MenuItem>
            <MenuItem icon={ArrowDown} disabled={!order.canMoveDown} onClick={order.onMoveDown}>
              Move down
            </MenuItem>
          </>
        )}
      </MenuContent>
    </Menu>
  );
}
