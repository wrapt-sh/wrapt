import { resolveWorldRect, worldToScreen, type BoardItem } from '@wrapt/board-engine';
import { Icon } from '@wrapt/ui';
import {
  Bold,
  Italic,
  Link as LinkIcon,
  Link2,
  List,
  MessageSquare,
  Minus,
  MoreHorizontal,
  Shapes,
  Strikethrough,
  Table as TableIcon,
  Tag as TagIcon,
  Type,
  X,
  type LucideIcon,
} from 'lucide-react';
import { useState, type MouseEvent, type ReactNode } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { itemRect } from '../../canvas/comments/jump';
import { isInteractiveItem } from '../../canvas/edit-store';
import { cssColor, shapeKind } from '../../canvas/item-style';
import {
  addTag,
  applyStyle,
  CARD_ACCENTS,
  colorLabel,
  controlsFor,
  currentSize,
  FRAME_FILLS,
  itemTagList,
  PEN_COLORS,
  PEN_WIDTHS,
  QUICK_STICKY_COLORS,
  removeTag,
  SHAPE_BORDERS,
  SHAPE_FILLS,
  SHAPE_KINDS,
  STICKY_PALETTE_NAMES,
  TEXT_SIZES,
  type ChoiceOption,
} from '../../canvas/style-model';
import { useStoreChange } from '../../canvas/store-hooks';
import { execFormat, type TextFormat } from '../../canvas/text/format';
import { safeHref } from '../../canvas/text/dom-blocks';
import { useBoardUiState, useItemMenu, usePreview } from '../../canvas/ui-hooks';

type Panel = 'colors' | 'size' | 'shape' | 'fill' | 'stroke' | 'accent' | 'link' | 'width' | 'tags';

/** Keeps the editor's focus and selection while a toolbar button is pressed. */
export function keepFocus(event: MouseEvent): void {
  event.preventDefault();
}

export const TOOLBAR_BUTTON =
  'grid size-6 shrink-0 cursor-pointer place-items-center rounded-md text-fg-2 hover:bg-hover hover:text-fg aria-pressed:bg-accent-soft aria-pressed:text-accent-ink';

export function ToolButton({
  label,
  icon,
  pressed,
  onClick,
  more,
}: {
  label: string;
  icon: LucideIcon;
  pressed?: boolean;
  onClick: () => void;
  more?: boolean;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      {...(pressed === undefined ? {} : { 'aria-pressed': pressed })}
      {...(more === true ? { 'data-bd-more': '' } : {})}
      className={TOOLBAR_BUTTON}
      onMouseDown={keepFocus}
      onClick={onClick}
    >
      <Icon icon={icon} size={14} />
    </button>
  );
}

export function Separator() {
  return <span aria-hidden="true" className="bd-tsep mx-1 h-[18px] w-px self-center bg-line" />;
}

export function Swatch({
  name,
  label,
  on,
  onPick,
}: {
  name: string;
  label: string;
  on: boolean;
  onPick: () => void;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={on}
      onMouseDown={keepFocus}
      onClick={onPick}
      className={`bd-sw mx-0.5 size-[18px] shrink-0 cursor-pointer rounded-full shadow-[inset_0_0_0_1px_rgba(0,0,0,.12)] ${
        on ? 'on shadow-[0_0_0_2px_var(--surface),0_0_0_4px_var(--accent)]' : ''
      }`}
      style={{ background: name === 'none' ? 'transparent' : cssColor(name, 'var(--surface)') }}
    />
  );
}

/** A grid of choices under the toolbar. */
export function PanelBox({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div
      role="group"
      aria-label={label}
      className="absolute top-full left-1/2 mt-1.5 flex max-w-[260px] -translate-x-1/2 flex-wrap items-center gap-1 rounded-[10px] border border-line bg-surface p-2 shadow-md"
    >
      {children}
    </div>
  );
}

export function ChoiceButton({
  option,
  on,
  onPick,
}: {
  option: ChoiceOption;
  on: boolean;
  onPick: () => void;
}) {
  return (
    <button
      type="button"
      aria-pressed={on}
      onMouseDown={keepFocus}
      onClick={onPick}
      className="h-6 cursor-pointer rounded-md px-2 text-[12.5px] text-fg-2 hover:bg-hover hover:text-fg aria-pressed:bg-accent-soft aria-pressed:text-accent-ink"
    >
      {option.label}
    </button>
  );
}

function styleValue(item: BoardItem, key: string, fallback: string): string {
  const value = item.s[key];
  return typeof value === 'string' && value !== '' ? value : fallback;
}

/** The link field of the text toolbar: it applies a link to the text that was selected. */
function LinkField({ ui, saved }: { ui: BoardUi; saved: Range | null }) {
  const [value, setValue] = useState('');
  const apply = (href: string | undefined): void => {
    const editor = document.querySelector<HTMLElement>('[data-bd-editor]');
    if (!editor) return;
    editor.focus({ preventScroll: true });
    if (saved) {
      const selection = window.getSelection();
      selection?.removeAllRanges();
      selection?.addRange(saved);
    }
    if (href === undefined) execFormat('unlink');
    else execFormat('link', href);
  };
  return (
    <form
      className="flex items-center gap-1"
      onSubmit={(event) => {
        event.preventDefault();
        const href = safeHref(value);
        if (href === undefined) {
          ui.options.notify?.('That is not a link', 'Use http, https, mailto or a path.');
          return;
        }
        apply(href);
      }}
    >
      <input
        aria-label="Link address"
        value={value}
        placeholder="https://"
        onChange={(event) => {
          setValue(event.target.value);
        }}
        className="h-6 w-40 rounded-md border border-line-control bg-surface px-2 text-[12.5px] text-fg"
      />
      <button
        type="submit"
        className="h-6 cursor-pointer rounded-md px-2 text-[12.5px] text-accent hover:bg-hover"
      >
        Apply
      </button>
      <button
        type="button"
        onMouseDown={keepFocus}
        onClick={() => {
          apply(undefined);
        }}
        className="h-6 cursor-pointer rounded-md px-2 text-[12.5px] text-fg-2 hover:bg-hover"
      >
        Remove link
      </button>
    </form>
  );
}

/**
 * The tag editor (mockup `.tagbox`): the item's tags as chips and a field. Enter or a comma adds
 * the tag, Backspace in the empty field takes the last one off, each chip has a remove button.
 * Every change is one undo step; an item holds at most 10 tags of at most 24 characters.
 */
function TagEditor({ ui, item }: { ui: BoardUi; item: BoardItem }) {
  const store = ui.session.store;
  const [text, setText] = useState('');
  const tags = itemTagList(item);
  const commit = (): void => {
    const value = text.trim();
    if (value !== '') addTag(store, item, value);
    setText('');
  };
  return (
    <div data-slot="tag-editor" className="bd-tagpop flex w-[240px] flex-col gap-1.5">
      <div className="tagbox open flex min-h-8 flex-wrap items-center gap-1 rounded-md border border-line-control bg-surface px-1.5 py-1">
        {tags.map((tag) => (
          <span
            key={tag}
            className="tchip inline-flex h-[22px] items-center gap-0.5 rounded-full bg-sunken pr-0.5 pl-2 text-[12px] text-fg-2"
          >
            {tag}
            <button
              type="button"
              aria-label={`Remove tag ${tag}`}
              className="grid size-[18px] cursor-pointer place-items-center rounded-full text-fg-3 hover:bg-hover hover:text-fg"
              onClick={() => {
                removeTag(store, item, tag);
              }}
            >
              <Icon icon={X} size={11} />
            </button>
          </span>
        ))}
        <input
          // eslint-disable-next-line jsx-a11y/no-autofocus -- the person just opened the tag editor
          autoFocus
          aria-label="Add a tag"
          value={text}
          maxLength={48}
          placeholder={tags.length === 0 ? 'Add a tag' : ''}
          className="tag-in h-[22px] min-w-16 flex-1 bg-transparent px-1 text-[12.5px] text-fg outline-none placeholder:text-fg-3"
          onChange={(event) => {
            setText(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter' || event.key === ',') {
              event.preventDefault();
              commit();
            } else if (event.key === 'Backspace' && text === '') {
              const last = tags[tags.length - 1];
              if (last !== undefined) removeTag(store, item, last);
            }
          }}
        />
      </div>
      <div className="bd-taghint px-0.5 text-[11.5px] text-fg-3">Enter adds, up to 10 tags</div>
    </div>
  );
}

function ToolbarFor({ ui, item }: { ui: BoardUi; item: BoardItem }) {
  const store = ui.session.store;
  const { size, editingId, readOnly } = useBoardUiState(ui);
  const menu = useItemMenu(ui);
  const [panel, setPanel] = useState<Panel | null>(null);
  // The selection of the text, kept while the link field has the focus.
  const [savedRange, setSavedRange] = useState<Range | null>(null);
  const rect = resolveWorldRect(store.items(), item.id);
  if (!rect) return null;
  const viewport = store.viewport;
  const top = worldToScreen(viewport, { x: rect.x + rect.w / 2, y: rect.y });
  const bottom = worldToScreen(viewport, { x: 0, y: rect.y + rect.h });
  // Above the item (the mockup puts it 52 px over the top edge), below it when there is no room.
  const y = top.y - 52 < 8 ? bottom.y + 12 : top.y - 52;
  const x = Math.min(Math.max(top.x, 170), Math.max(170, size.width - 170));

  const controls = controlsFor(item.t);
  const editing = editingId === item.id;
  // A read-only person (a commenter) gets none of the style controls.
  const locked = item.lock || readOnly;
  const toggle = (next: Panel): void => {
    setPanel((current) => (current === next ? null : next));
  };
  const choose = (patch: Record<string, unknown>): void => {
    applyStyle(store, item.id, patch);
    setPanel(null);
  };
  const format = (what: TextFormat): void => {
    execFormat(what);
  };
  const openLink = (): void => {
    const selection = window.getSelection();
    setSavedRange(
      selection && selection.rangeCount > 0 ? selection.getRangeAt(0).cloneRange() : null,
    );
    toggle('link');
  };

  const fill = styleValue(
    item,
    'fill',
    item.t === 'sticky' ? 'light_yellow' : item.t === 'frame' ? 'frame' : 'surface',
  );
  const stroke = styleValue(item, 'stroke', item.t === 'card' ? 'line2' : 'muted');
  const kind = shapeKind(item);
  const penColor = styleValue(item, 'color', 'ink');
  const penWidth = typeof item.s['width'] === 'number' ? item.s['width'] : 3;
  const header = item.s['header'] !== false;
  const choosePen = (patch: { color?: string; width?: number }): void => {
    choose(patch);
    // The next strokes the pen draws keep the choice.
    ui.session.controller.setPenStyle(patch);
  };

  return (
    <div
      data-bd-ui=""
      data-slot="style-toolbar"
      role="toolbar"
      aria-label="Item style"
      className="bd-ft absolute z-[8] flex -translate-x-1/2 items-center gap-0.5 rounded-[10px] border border-line bg-surface p-1 shadow-md"
      style={{ left: x, top: y }}
    >
      {!locked && controls.stickyColor && (
        <>
          {QUICK_STICKY_COLORS.map((name) => (
            <Swatch
              key={name}
              name={name}
              label={colorLabel(name)}
              on={fill === name}
              onPick={() => {
                choose({ fill: name });
              }}
            />
          ))}
          <button
            type="button"
            aria-label="More colours"
            title="More colours"
            aria-expanded={panel === 'colors'}
            onMouseDown={keepFocus}
            onClick={() => {
              toggle('colors');
            }}
            className="h-6 cursor-pointer rounded-md px-1.5 text-[12px] text-fg-2 hover:bg-hover hover:text-fg"
          >
            More
          </button>
          <Separator />
        </>
      )}
      {!locked && controls.pen && (
        <>
          {PEN_COLORS.map((option) => (
            <Swatch
              key={option.value}
              name={option.value}
              label={option.label}
              on={penColor === option.value}
              onPick={() => {
                choosePen({ color: option.value });
              }}
            />
          ))}
          <ToolButton
            label="Line width"
            icon={Minus}
            pressed={panel === 'width'}
            onClick={() => {
              toggle('width');
            }}
          />
          <Separator />
        </>
      )}
      {!locked && controls.tableHeader && (
        <>
          <ToolButton
            label="Header row"
            icon={TableIcon}
            pressed={header}
            onClick={() => {
              choose({ header: !header });
            }}
          />
          <Separator />
        </>
      )}
      {!locked && controls.shapeKind && (
        <ToolButton
          label="Shape kind"
          icon={Shapes}
          pressed={panel === 'shape'}
          onClick={() => {
            toggle('shape');
          }}
        />
      )}
      {!locked && controls.fill && (
        <button
          type="button"
          aria-label="Fill"
          title="Fill"
          aria-expanded={panel === 'fill'}
          onMouseDown={keepFocus}
          onClick={() => {
            toggle('fill');
          }}
          className="grid size-6 cursor-pointer place-items-center rounded-md hover:bg-hover"
        >
          <span
            aria-hidden="true"
            className="size-3.5 rounded-xs border border-line-2"
            style={{ background: cssColor(fill, 'var(--surface)') }}
          />
        </button>
      )}
      {!locked && controls.border && (
        <button
          type="button"
          aria-label="Border"
          title="Border"
          aria-expanded={panel === 'stroke'}
          onMouseDown={keepFocus}
          onClick={() => {
            toggle('stroke');
          }}
          className="grid size-6 cursor-pointer place-items-center rounded-md hover:bg-hover"
        >
          <span
            aria-hidden="true"
            className="size-3.5 rounded-xs border-2"
            style={{ borderColor: cssColor(stroke, 'var(--fg-2)') }}
          />
        </button>
      )}
      {!locked && controls.accent && (
        <button
          type="button"
          aria-label="Card accent"
          title="Card accent"
          aria-expanded={panel === 'accent'}
          onMouseDown={keepFocus}
          onClick={() => {
            toggle('accent');
          }}
          className="grid size-6 cursor-pointer place-items-center rounded-md hover:bg-hover"
        >
          <span
            aria-hidden="true"
            className="size-3.5 rounded-xs border-2"
            style={{ borderColor: cssColor(stroke, 'var(--line-2)') }}
          />
        </button>
      )}
      {!locked && controls.size && (
        <ToolButton
          label="Text size"
          icon={Type}
          pressed={panel === 'size'}
          onClick={() => {
            toggle('size');
          }}
        />
      )}
      {!locked && controls.tags && (
        <ToolButton
          label="Tags"
          icon={TagIcon}
          pressed={panel === 'tags'}
          onClick={() => {
            toggle('tags');
          }}
        />
      )}
      {!locked && editing && (
        <>
          <Separator />
          <ToolButton
            label="Bold"
            icon={Bold}
            onClick={() => {
              format('bold');
            }}
          />
          <ToolButton
            label="Italic"
            icon={Italic}
            onClick={() => {
              format('italic');
            }}
          />
          <ToolButton
            label="Strikethrough"
            icon={Strikethrough}
            onClick={() => {
              format('strike');
            }}
          />
          <ToolButton
            label="Bullet list"
            icon={List}
            onClick={() => {
              format('list');
            }}
          />
          <ToolButton label="Link" icon={LinkIcon} pressed={panel === 'link'} onClick={openLink} />
        </>
      )}
      <Separator />
      <ToolButton
        label="Copy link to item"
        icon={Link2}
        onClick={() => {
          void ui.copyLink(item.id);
        }}
      />
      <ToolButton
        label="Comment"
        icon={MessageSquare}
        onClick={() => {
          const rect = itemRect(ui, item.id);
          ui.commentRequest.set({ point: { x: rect?.x ?? 0, y: rect?.y ?? 0 }, itemId: item.id });
        }}
      />
      <ToolButton
        label="More"
        icon={MoreHorizontal}
        more
        pressed={menu !== null}
        onClick={() => {
          if (menu === null) ui.openMenu(item.id, { x: x - 110, y: y + 40 });
          else ui.closeMenu();
        }}
      />
      {panel === 'colors' && (
        <PanelBox label="Colours">
          {STICKY_PALETTE_NAMES.map((name) => (
            <Swatch
              key={name}
              name={name}
              label={colorLabel(name)}
              on={fill === name}
              onPick={() => {
                choose({ fill: name });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'size' && (
        <PanelBox label="Text size">
          {TEXT_SIZES.map((value) => (
            <ChoiceButton
              key={value}
              option={{ value: String(value), label: String(value) }}
              on={currentSize(item) === value}
              onPick={() => {
                choose({ fs: value });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'shape' && (
        <PanelBox label="Shape kind">
          {SHAPE_KINDS.map((option) => (
            <ChoiceButton
              key={option.value}
              option={option}
              on={kind === option.value}
              onPick={() => {
                choose({ shape: option.value });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'fill' && (
        <PanelBox label="Fill">
          {(item.t === 'frame' ? FRAME_FILLS : SHAPE_FILLS).map((option) => (
            <Swatch
              key={option.value}
              name={option.value}
              label={option.label}
              on={fill === option.value}
              onPick={() => {
                choose({ fill: option.value });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'stroke' && (
        <PanelBox label="Border">
          {SHAPE_BORDERS.map((option) => (
            <Swatch
              key={option.value}
              name={option.value}
              label={option.label}
              on={stroke === option.value}
              onPick={() => {
                choose({ stroke: option.value });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'accent' && (
        <PanelBox label="Card accent">
          {CARD_ACCENTS.map((option) => (
            <ChoiceButton
              key={option.value}
              option={option}
              on={stroke === option.value}
              onPick={() => {
                choose({ stroke: option.value });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'width' && (
        <PanelBox label="Line width">
          {PEN_WIDTHS.map((value) => (
            <ChoiceButton
              key={value}
              option={{ value: String(value), label: String(value) }}
              on={penWidth === value}
              onPick={() => {
                choosePen({ width: value });
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'tags' && (
        <PanelBox label="Tags">
          <TagEditor ui={ui} item={item} />
        </PanelBox>
      )}
      {panel === 'link' && (
        <PanelBox label="Link">
          <LinkField ui={ui} saved={savedRange} />
        </PanelBox>
      )}
    </div>
  );
}

/**
 * The style toolbar (mockup `.bd-ft`): over the one selected item, with the choices that item
 * type has (sticky colours, text size, shape kind, fill and border, card accent), the text format
 * buttons while its text is being edited, Copy link and the item menu. Each choice is one
 * transaction. A read-only person sees nothing, and nothing shows while an item is being dragged.
 * A connector gets `ConnectorToolbar` instead.
 */
export function StyleToolbar({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  useStoreChange(store, 'selection');
  useStoreChange(store, 'viewport');
  const { readOnly, canComment } = useBoardUiState(ui);
  const preview = usePreview(ui);
  const selection = store.selection;
  // A commenter gets the toolbar with Copy link, Comment and More; nothing that writes.
  if ((readOnly && !canComment) || selection.length !== 1) return null;
  const id = selection[0];
  const item = id === undefined ? undefined : store.item(id);
  // A connector has its own toolbar (`ConnectorToolbar`).
  if (!isInteractiveItem(item) || item.t === 'connector') return null;
  if (preview?.ghosts.some((ghost) => ghost.id !== null) === true) return null;
  return <ToolbarFor key={item.id} ui={ui} item={item} />;
}
