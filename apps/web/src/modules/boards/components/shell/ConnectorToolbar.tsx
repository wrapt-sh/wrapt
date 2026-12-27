import {
  applyConnectorStyle,
  connectorHeads,
  CONNECTOR_PRESETS,
  styleOf,
  type ConnectorStyle,
  removeItems,
  resolveConnectorItem,
  worldToScreen,
  type BoardItem,
} from '@wrapt/board-engine';
import {
  CornerDownRight,
  Link2,
  Minus,
  MoreHorizontal,
  Pencil,
  Spline,
  Trash2,
  X,
} from 'lucide-react';
import { useState } from 'react';
import {
  addSavedStyle,
  loadSavedStyles,
  MAX_SAVED_STYLES,
  MAX_STYLE_NAME,
  persistSavedStyles,
  type SavedConnectorStyle,
} from '../../canvas/connectors/connector-styles';
import type { BoardUi } from '../../canvas/board-ui';
import { isInteractiveItem } from '../../canvas/edit-store';
import { cssColor } from '../../canvas/item-style';
import { useStoreChange } from '../../canvas/store-hooks';
import { useBoardUiState, useItemMenu, usePreview } from '../../canvas/ui-hooks';
import {
  chooseHead,
  chooseShape,
  chooseStyle,
  CONNECTOR_COLORS,
  CONNECTOR_DASHES,
  CONNECTOR_WIDTHS,
  connectorWidth,
  HEAD_CHOICES,
  CONNECTOR_SHAPES,
  shapeOfConnector,
} from '../../canvas/connectors/connector-ui';
import { ChoiceButton, keepFocus, PanelBox, Separator, Swatch, ToolButton } from './StyleToolbar';

type Panel = 'start' | 'end' | 'color' | 'width' | 'dash' | 'styles';

const SHAPE_ICONS = { straight: Minus, elbow: CornerDownRight, curved: Spline } as const;

const TEXT_BUTTON =
  'h-6 cursor-pointer rounded-md px-1.5 text-[12px] text-fg-2 hover:bg-hover hover:text-fg aria-expanded:bg-accent-soft aria-expanded:text-accent-ink';

function stroke(item: BoardItem): string {
  const value = item.s['stroke'];
  return typeof value === 'string' && value !== '' ? value : 'muted';
}

function dash(item: BoardItem): string {
  const value = item.s['dash'];
  return value === 'dashed' || value === 'dotted' ? value : 'solid';
}

function StylePreview({ style }: { style: ConnectorStyle }) {
  const color = cssColor(style.stroke, 'var(--fg-2)');
  const dash =
    style.dash === 'dashed'
      ? '6 4'
      : style.dash === 'dotted'
        ? '1 5'
        : Array.isArray(style.dash)
          ? style.dash.join(' ')
          : undefined;
  return (
    <svg viewBox="0 0 40 12" width="40" height="12" aria-hidden="true" className="shrink-0">
      <path
        d={`M2 6 H${style.bh === 'none' ? '38' : '33'}`}
        stroke={color}
        strokeWidth={Math.min(style.sw, 4)}
        {...(dash === undefined ? {} : { strokeDasharray: dash })}
        fill="none"
      />
      {style.bh !== 'none' && <path d="M32 2 38 6 32 10z" fill={color} />}
      {style.ah !== 'none' && <path d="M8 2 2 6 8 10z" fill={color} />}
    </svg>
  );
}

const STYLE_ROW =
  'flex h-[30px] min-w-0 flex-1 cursor-pointer items-center gap-2.5 rounded-md px-1.5 text-left text-[12.5px] text-fg-2 hover:bg-hover hover:text-fg';
const STYLE_HEAD =
  'px-1.5 pt-1.5 pb-0.5 text-[11px] font-semibold tracking-[0.04em] text-fg-3 uppercase';

/**
 * The Styles menu (mockup `.bd-stylepop`): built-in presets, the person's saved styles, and
 * "Save current style". Picking one applies it to every selected connector in one undo step.
 */
function StylesMenu({
  current,
  onApply,
}: {
  current: ConnectorStyle;
  onApply: (style: ConnectorStyle) => void;
}) {
  const [saved, setSaved] = useState<SavedConnectorStyle[]>(() => loadSavedStyles());
  const [name, setName] = useState('');
  const full = saved.length >= MAX_SAVED_STYLES;
  const update = (next: SavedConnectorStyle[]): void => {
    // A refused write still leaves the list usable for this visit.
    persistSavedStyles(next);
    setSaved(next);
  };
  const save = (): void => {
    const next = addSavedStyle(saved, name, current);
    if (next === null) return;
    update(next);
    setName('');
  };
  return (
    <div
      role="menu"
      aria-label="Connector styles"
      className="bd-pop bd-stylepop absolute top-full left-1/2 mt-1.5 flex w-[248px] -translate-x-1/2 flex-col gap-0.5 rounded-[10px] border border-line bg-surface p-1.5 shadow-md"
    >
      <div className={STYLE_HEAD}>Presets</div>
      {CONNECTOR_PRESETS.map((preset) => (
        <div key={preset.id} className="bd-stopt flex items-center gap-0.5">
          <button
            type="button"
            role="menuitem"
            title={`Apply ${preset.name}`}
            onMouseDown={keepFocus}
            onClick={() => {
              onApply(preset.style);
            }}
            className={STYLE_ROW}
          >
            <StylePreview style={preset.style} />
            <span className="grow truncate">{preset.name}</span>
          </button>
        </div>
      ))}
      <div className={STYLE_HEAD}>Saved styles</div>
      {saved.length === 0 && (
        <div className="px-1.5 text-[11.5px] text-fg-3">
          None yet. Style a connector, then save it.
        </div>
      )}
      {saved.map((entry) => (
        <div key={entry.id} className="bd-stopt flex items-center gap-0.5">
          <button
            type="button"
            role="menuitem"
            title={`Apply ${entry.name}`}
            onMouseDown={keepFocus}
            onClick={() => {
              onApply(entry.style);
            }}
            className={STYLE_ROW}
          >
            <StylePreview style={entry.style} />
            <span className="grow truncate">{entry.name}</span>
          </button>
          <button
            type="button"
            aria-label={`Remove style ${entry.name}`}
            title="Remove"
            onMouseDown={keepFocus}
            onClick={() => {
              update(saved.filter((other) => other.id !== entry.id));
            }}
            className="grid size-6 shrink-0 cursor-pointer place-items-center rounded-md text-fg-3 hover:bg-hover hover:text-fg"
          >
            <X className="size-3.5" aria-hidden="true" />
          </button>
        </div>
      ))}
      <div className="bd-stsave mt-1 flex gap-1.5 border-t border-line px-0.5 pt-1.5">
        <input
          type="text"
          aria-label="Style name"
          placeholder="Style name"
          maxLength={MAX_STYLE_NAME}
          value={name}
          onChange={(event) => {
            setName(event.target.value);
          }}
          onKeyDown={(event) => {
            event.stopPropagation();
            if (event.key === 'Enter') {
              event.preventDefault();
              save();
            }
          }}
          className="h-7 min-w-0 flex-1 rounded-md border border-line bg-surface px-2 text-[12px] text-fg outline-none focus:border-accent"
        />
        <button
          type="button"
          disabled={full || name.trim() === ''}
          onMouseDown={keepFocus}
          onClick={save}
          className="h-7 shrink-0 cursor-pointer rounded-md border border-line bg-surface px-2 text-[12px] text-fg hover:bg-hover disabled:cursor-default disabled:opacity-50"
        >
          Save current style
        </button>
      </div>
      <div className="px-1.5 text-[11.5px] text-fg-3">
        {String(saved.length)} of {String(MAX_SAVED_STYLES)} saved, on this device
      </div>
    </div>
  );
}

function ToolbarFor({ ui, item, ids }: { ui: BoardUi; item: BoardItem; ids: readonly string[] }) {
  const store = ui.session.store;
  const { size } = useBoardUiState(ui);
  const menu = useItemMenu(ui);
  const [panel, setPanel] = useState<Panel | null>(null);
  const resolved = resolveConnectorItem(item, store.items());
  if (!resolved) return null;
  const viewport = store.viewport;
  const top = worldToScreen(viewport, {
    x: resolved.bbox.x + resolved.bbox.w / 2,
    y: resolved.bbox.y,
  });
  const bottom = worldToScreen(viewport, { x: 0, y: resolved.bbox.y + resolved.bbox.h });
  // Above the line (as the item toolbar is above an item), below it when there is no room.
  const y = top.y - 52 < 8 ? bottom.y + 12 : top.y - 52;
  const x = Math.min(Math.max(top.x, 170), Math.max(170, size.width - 170));

  const unlocked = ids.filter((id) => store.item(id)?.lock !== true);
  const locked = unlocked.length === 0;
  const heads = connectorHeads(item);
  const shape = shapeOfConnector(item);
  const toggle = (next: Panel): void => {
    setPanel((current) => (current === next ? null : next));
  };
  const multi = ids.length > 1;
  const applyStyle = (style: ConnectorStyle): void => {
    store.gestureEnd();
    applyConnectorStyle(store, unlocked, style);
    store.gestureEnd();
    setPanel(null);
  };
  const stylesButton = (
    <button
      type="button"
      aria-label="Styles"
      title="Connector styles"
      aria-haspopup="menu"
      aria-expanded={panel === 'styles'}
      onMouseDown={keepFocus}
      onClick={() => {
        toggle('styles');
      }}
      className={TEXT_BUTTON}
    >
      Styles
    </button>
  );
  const close = (): void => {
    setPanel(null);
  };

  return (
    <div
      data-bd-ui=""
      data-slot="connector-toolbar"
      role="toolbar"
      aria-label="Connector style"
      className="bd-ft absolute z-[8] flex -translate-x-1/2 items-center gap-0.5 rounded-[10px] border border-line bg-surface p-1 shadow-md"
      style={{ left: x, top: y }}
    >
      {!locked && multi && stylesButton}
      {!locked && !multi && (
        <>
          {CONNECTOR_SHAPES.map((option) => (
            <ToolButton
              key={option.value}
              label={option.label}
              icon={SHAPE_ICONS[option.value]}
              pressed={shape === option.value}
              onClick={() => {
                chooseShape(store, item.id, option.value);
              }}
            />
          ))}
          <Separator />
          <button
            type="button"
            aria-label="Start arrowhead"
            title="Start arrowhead"
            aria-expanded={panel === 'start'}
            onMouseDown={keepFocus}
            onClick={() => {
              toggle('start');
            }}
            className={TEXT_BUTTON}
          >
            Start
          </button>
          <button
            type="button"
            aria-label="End arrowhead"
            title="End arrowhead"
            aria-expanded={panel === 'end'}
            onMouseDown={keepFocus}
            onClick={() => {
              toggle('end');
            }}
            className={TEXT_BUTTON}
          >
            End
          </button>
          <button
            type="button"
            aria-label="Colour"
            title="Colour"
            aria-expanded={panel === 'color'}
            onMouseDown={keepFocus}
            onClick={() => {
              toggle('color');
            }}
            className="grid size-6 cursor-pointer place-items-center rounded-md hover:bg-hover"
          >
            <span
              aria-hidden="true"
              className="size-3.5 rounded-full border border-line-2"
              style={{ background: cssColor(stroke(item), 'var(--fg-2)') }}
            />
          </button>
          <button
            type="button"
            aria-label="Width"
            title="Width"
            aria-expanded={panel === 'width'}
            onMouseDown={keepFocus}
            onClick={() => {
              toggle('width');
            }}
            className={TEXT_BUTTON}
          >
            Width
          </button>
          <button
            type="button"
            aria-label="Dash"
            title="Dash"
            aria-expanded={panel === 'dash'}
            onMouseDown={keepFocus}
            onClick={() => {
              toggle('dash');
            }}
            className={TEXT_BUTTON}
          >
            Dash
          </button>
          <Separator />
          {stylesButton}
          <Separator />
          <ToolButton
            label="Edit label"
            icon={Pencil}
            onClick={() => {
              ui.startEditing(item.id);
            }}
          />
        </>
      )}
      {!multi && (
        <ToolButton
          label="Copy link to item"
          icon={Link2}
          onClick={() => {
            void ui.copyLink(item.id);
          }}
        />
      )}
      {!locked && !multi && (
        <ToolButton
          label="Delete connector"
          icon={Trash2}
          onClick={() => {
            store.gestureEnd();
            removeItems(store, [item.id], { frameChildren: 'delete' });
            store.gestureEnd();
          }}
        />
      )}
      {!multi && (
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
      )}
      {panel === 'styles' && !locked && <StylesMenu current={styleOf(item)} onApply={applyStyle} />}
      {panel === 'start' && (
        <PanelBox label="Start arrowhead">
          {HEAD_CHOICES.map((option) => (
            <ChoiceButton
              key={option.value}
              option={option}
              on={heads.a === option.value}
              onPick={() => {
                chooseHead(store, item.id, 'a', option.value);
                close();
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'end' && (
        <PanelBox label="End arrowhead">
          {HEAD_CHOICES.map((option) => (
            <ChoiceButton
              key={option.value}
              option={option}
              on={heads.b === option.value}
              onPick={() => {
                chooseHead(store, item.id, 'b', option.value);
                close();
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'color' && (
        <PanelBox label="Colour">
          {CONNECTOR_COLORS.map((option) => (
            <Swatch
              key={option.value}
              name={option.value}
              label={option.label}
              on={stroke(item) === option.value}
              onPick={() => {
                chooseStyle(store, item.id, { stroke: option.value });
                close();
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'width' && (
        <PanelBox label="Width">
          {CONNECTOR_WIDTHS.map((option) => (
            <ChoiceButton
              key={option.value}
              option={option}
              on={connectorWidth(item) === Number(option.value)}
              onPick={() => {
                chooseStyle(store, item.id, { sw: Number(option.value) });
                close();
              }}
            />
          ))}
        </PanelBox>
      )}
      {panel === 'dash' && (
        <PanelBox label="Dash">
          {CONNECTOR_DASHES.map((option) => (
            <ChoiceButton
              key={option.value}
              option={option}
              on={dash(item) === option.value}
              onPick={() => {
                chooseStyle(store, item.id, { dash: option.value });
                close();
              }}
            />
          ))}
        </PanelBox>
      )}
    </div>
  );
}

/**
 * The style toolbar of a selected connector (the connector variant of mockup `.bd-ft`): shape,
 * arrowheads at each end, colour, width, dash, label, link, delete. Each choice is one
 * transaction. A read-only person sees nothing, and nothing shows while a gesture is under way.
 */
export function ConnectorToolbar({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  useStoreChange(store, 'selection');
  useStoreChange(store, 'viewport');
  const { readOnly } = useBoardUiState(ui);
  const preview = usePreview(ui);
  const selection = store.selection;
  if (readOnly || selection.length === 0) return null;
  const connectors = selection.map((id) => store.item(id));
  const item = connectors[0];
  if (!connectors.every((entry) => isInteractiveItem(entry) && entry.t === 'connector'))
    return null;
  if (!isInteractiveItem(item)) return null;
  if (preview !== null && (preview.ghosts.length > 0 || preview.connectorPreview !== null)) {
    return null;
  }
  return <ToolbarFor key={selection.join(',')} ui={ui} item={item} ids={selection} />;
}
