import {
  bringToFront,
  isHttpUrl,
  normalizeCells,
  MAX_TABLE_DIM,
  duplicateItems,
  lockItems,
  removeItems,
  sendToBack,
  typeHasText,
  type BoardItem,
} from '@wrapt/board-engine';
import { Icon, Kbd } from '@wrapt/ui';
import {
  ArrowDownToLine,
  ArrowUpToLine,
  Copy,
  Download,
  ExternalLink,
  Link2,
  Lock,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
  Unlock,
  Upload,
  X,
  type LucideIcon,
} from 'lucide-react';
import { useEffect, useRef, type KeyboardEvent } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { boardExtensions, useRegistry } from '../../canvas/extensions';
import { boardFileUrl } from '../../canvas/items/Image';
import { useStoreChange } from '../../canvas/store-hooks';
import { useBoardUiState, useItemMenu } from '../../canvas/ui-hooks';

export interface ItemMenuEntry {
  id: string;
  label: string;
  icon: LucideIcon;
  keys?: string;
  danger?: boolean;
  disabled?: boolean;
  run: () => void;
  /** A separator goes before this entry. */
  separated?: boolean;
}

/** The items the menu acts on: the selection when it holds the item, else the item alone. */
function targets(ui: BoardUi, id: string): BoardItem[] {
  const store = ui.session.store;
  const ids = store.selection.includes(id) ? store.selection : [id];
  return ids.flatMap((one) => {
    const item = store.item(one);
    return item ? [item] : [];
  });
}

/**
 * The entries of the V1 kinds (mockup `BD_MENU`): rows and columns of a table; open, load or
 * refresh the preview and edit the link of an embed card; download or replace a file. Loading the
 * preview is the person's own request (never done while rendering), shown on every embed.
 */
function kindEntries(ui: BoardUi, item: BoardItem | undefined): ItemMenuEntry[] {
  if (item === undefined) return [];
  const id = item.id;
  const close = (): void => {
    ui.closeMenu();
  };
  if (item.t === 'table') {
    const cells = normalizeCells(item.d['cells']);
    const rows = cells.length;
    const cols = cells[0]?.length ?? 1;
    const locked = item.lock;
    return [
      {
        id: 'row-add',
        label: 'Add row below',
        icon: Plus,
        disabled: locked || rows >= MAX_TABLE_DIM,
        run: () => {
          close();
          ui.changeTable(id, 'add-row');
        },
      },
      {
        id: 'col-add',
        label: 'Add column right',
        icon: Plus,
        disabled: locked || cols >= MAX_TABLE_DIM,
        run: () => {
          close();
          ui.changeTable(id, 'add-col');
        },
      },
      {
        id: 'row-remove',
        label: 'Remove last row',
        icon: X,
        disabled: locked || rows <= 1,
        run: () => {
          close();
          ui.changeTable(id, 'remove-row');
        },
      },
      {
        id: 'col-remove',
        label: 'Remove last column',
        icon: X,
        disabled: locked || cols <= 1,
        run: () => {
          close();
          ui.changeTable(id, 'remove-col');
        },
      },
    ];
  }
  if (item.t === 'embed') {
    const url = item.d['url'];
    const hasUrl = isHttpUrl(url);
    const previewed = typeof item.d['title'] === 'string' && item.d['title'] !== '';
    return [
      {
        id: 'open-link',
        label: 'Open link',
        icon: ExternalLink,
        disabled: !hasUrl,
        run: () => {
          close();
          ui.openEmbedLink(id);
        },
      },
      {
        id: 'preview',
        label: previewed ? 'Refresh preview' : 'Load preview',
        icon: RefreshCw,
        disabled: !hasUrl || item.lock || ui.options.linkPreview === undefined,
        run: () => {
          close();
          void ui.loadEmbedPreview(id);
        },
      },
      {
        id: 'edit-url',
        label: 'Edit URL',
        icon: Pencil,
        disabled: item.lock,
        run: () => {
          close();
          ui.embedDialog.set({ mode: 'edit', id, url: typeof url === 'string' ? url : '' });
        },
      },
    ];
  }
  if (item.t === 'file') {
    const file = item.d['file'];
    return [
      {
        id: 'download',
        label: 'Download',
        icon: Download,
        disabled: typeof file !== 'string' || file === '',
        run: () => {
          close();
          if (typeof file === 'string' && file !== '') ui.openUrl(boardFileUrl(file));
        },
      },
      {
        id: 'replace-file',
        label: 'Replace file',
        icon: Upload,
        disabled: item.lock,
        run: () => {
          close();
          void ui.replaceFile(id);
        },
      },
    ];
  }
  return [];
}

/**
 * The entries of the item menu (mockup `BD_MENU`), then the entries other parts of the board
 * register (`boardExtensions.itemMenuExtras`: Convert to task, Comment), before Delete. Each
 * action is one transaction and one undo step. For a connector, Edit text edits its label.
 */
export function itemMenuEntries(ui: BoardUi, id: string): ItemMenuEntry[] {
  const store = ui.session.store;
  const items = targets(ui, id);
  const ids = items.map((item) => item.id);
  const allLocked = items.length > 0 && items.every((item) => item.lock);
  const single = items.length === 1 ? items[0] : undefined;
  const step = (change: () => void): void => {
    store.gestureEnd();
    change();
    store.gestureEnd();
    ui.closeMenu();
  };
  const extras = boardExtensions.itemMenuExtras
    .list()
    .flatMap((registration) => registration.entry(ui, id));
  const kind = kindEntries(ui, single);
  const entries: ItemMenuEntry[] = [
    ...kind,
    {
      id: 'edit',
      label: 'Edit text',
      icon: Pencil,
      keys: 'Enter',
      separated: kind.length > 0,
      disabled:
        single === undefined || !(typeHasText(single.t) || single.t === 'connector') || single.lock,
      run: () => {
        ui.closeMenu();
        ui.startEditing(id);
      },
    },
    {
      id: 'duplicate',
      label: 'Duplicate',
      icon: Copy,
      keys: '⌘D',
      run: () => {
        ui.closeMenu();
        duplicateItems(store, ids);
      },
    },
    {
      id: 'lock',
      label: allLocked ? 'Unlock' : 'Lock',
      icon: allLocked ? Unlock : Lock,
      keys: '⌘L',
      run: () => {
        step(() => {
          lockItems(store, ids, !allLocked);
        });
      },
    },
    {
      id: 'link',
      label: 'Copy link to item',
      icon: Link2,
      separated: true,
      disabled: single === undefined,
      run: () => {
        ui.closeMenu();
        void ui.copyLink(id);
      },
    },
    {
      id: 'front',
      label: 'Bring to front',
      icon: ArrowUpToLine,
      keys: '⇧⌘]',
      separated: true,
      run: () => {
        step(() => {
          bringToFront(store, ids);
        });
      },
    },
    {
      id: 'back',
      label: 'Send to back',
      icon: ArrowDownToLine,
      keys: '⇧⌘[',
      run: () => {
        step(() => {
          sendToBack(store, ids);
        });
      },
    },
  ];
  const remove: ItemMenuEntry = {
    id: 'delete',
    label: 'Delete',
    icon: Trash2,
    keys: '⌫',
    danger: true,
    separated: true,
    disabled: items.length === 0 || items.every((item) => item.lock),
    run: () => {
      // A frame that holds items asks what to do with them first (the frame delete dialog).
      if (ui.askFrameDelete(ids)) {
        ui.closeMenu();
        return;
      }
      step(() => {
        removeItems(store, ids, { frameChildren: 'delete' });
      });
    },
  };
  return [...entries, ...extras, remove];
}

const ITEM =
  'flex h-7 w-full cursor-default items-center gap-2 rounded-sm px-2 text-left text-md text-fg select-none hover:bg-hover focus-visible:bg-hover focus-visible:outline-none disabled:opacity-50 disabled:hover:bg-transparent';

/**
 * The item context menu (mockup `.bd-menu`), opened by a right click on an item or by the style
 * toolbar's More. Arrow keys move, Enter or Space runs, Escape and a click elsewhere close it. A
 * viewer never gets it; a commenter gets only Copy link and Comment.
 */
export function ItemMenu({ ui }: { ui: BoardUi }) {
  const menu = useItemMenu(ui);
  const { readOnly, canComment, size } = useBoardUiState(ui);
  useStoreChange(ui.session.store, 'any');
  // Re-read the entries when a part of the board registers or removes one.
  useRegistry(boardExtensions.itemMenuExtras);
  const ref = useRef<HTMLDivElement>(null);
  // A commenter gets the menu too, with the entries that write nothing: Copy link and Comment.
  const open = menu !== null && (!readOnly || canComment);

  useEffect(() => {
    if (!open) return;
    ref.current?.querySelector<HTMLButtonElement>('button:not([disabled])')?.focus();
    const onPointerDown = (event: PointerEvent): void => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (ref.current?.contains(target) || target.closest('[data-bd-more]')) return;
      ui.closeMenu();
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
    };
  }, [open, ui]);

  if (!open || !ui.session.store.item(menu.id)) return null;
  const entries = itemMenuEntries(ui, menu.id).filter(
    (entry) => !readOnly || entry.id === 'link' || entry.id === 'comment',
  );

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>): void => {
    const buttons = Array.from(
      ref.current?.querySelectorAll<HTMLButtonElement>('button:not([disabled])') ?? [],
    );
    const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
    let next: number | undefined;
    if (event.key === 'ArrowDown') next = (at + 1) % buttons.length;
    else if (event.key === 'ArrowUp') next = (at - 1 + buttons.length) % buttons.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = buttons.length - 1;
    if (next !== undefined) {
      event.preventDefault();
      buttons[next]?.focus();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      ui.closeMenu();
      ref.current
        ?.closest<HTMLElement>('[data-slot="board-canvas"]')
        ?.focus({ preventScroll: true });
    } else if (event.key === 'Tab') {
      ui.closeMenu();
    }
  };

  return (
    <div
      ref={ref}
      data-bd-ui=""
      data-slot="item-menu"
      role="menu"
      aria-label="Item"
      tabIndex={-1}
      onKeyDown={onKeyDown}
      className="bd-menu absolute z-30 flex min-w-[220px] flex-col rounded-[10px] border border-line bg-surface p-[5px] shadow-md"
      style={{
        left: Math.max(4, Math.min(menu.x, size.width - 230)),
        top: Math.max(4, Math.min(menu.y, size.height - 280)),
      }}
    >
      {entries.map((entry) => (
        <div key={entry.id} role="none">
          {entry.separated === true && <div role="separator" className="my-1 h-px bg-line" />}
          <button
            type="button"
            role="menuitem"
            disabled={entry.disabled === true}
            className={`${ITEM} ${entry.danger === true ? 'text-bad' : ''}`}
            onClick={entry.run}
          >
            <Icon
              icon={entry.icon}
              size={14}
              className={entry.danger === true ? '' : 'text-fg-3'}
            />
            <span>{entry.label}</span>
            {entry.keys !== undefined && <Kbd className="ml-auto">{entry.keys}</Kbd>}
          </button>
        </div>
      ))}
    </div>
  );
}
