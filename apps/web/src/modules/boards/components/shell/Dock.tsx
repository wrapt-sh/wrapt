import { Icon } from '@wrapt/ui';
import {
  File as FileIcon,
  Frame,
  Hand,
  Link as LinkIcon,
  MessageSquare,
  MousePointer2,
  Pencil,
  RectangleHorizontal,
  Shapes,
  Spline,
  StickyNote,
  Table as TableIcon,
  Type,
  type LucideIcon,
} from 'lucide-react';
import type { BoardTool, BoardUi } from '../../canvas/board-ui';
import { useBoardUiState } from '../../canvas/ui-hooks';
import { FrameTemplateMenu } from './FrameTemplateMenu';

interface DockTool {
  tool: BoardTool;
  /** Marks the key with a badge on the button, as the mockup does for the pen. */
  badge?: boolean;
  label: string;
  key: string;
  icon: LucideIcon;
}

/** The tools of the board, in the mockup's order (`BD_TOOLS`). */
export const DOCK_TOOLS: readonly DockTool[] = [
  { tool: 'select', label: 'Select', key: 'V', icon: MousePointer2 },
  { tool: 'hand', label: 'Hand', key: 'H', icon: Hand },
  { tool: 'sticky', label: 'Sticky note', key: 'N', icon: StickyNote },
  { tool: 'text', label: 'Text', key: 'T', icon: Type },
  { tool: 'shape', label: 'Shape', key: 'S', icon: Shapes },
  { tool: 'card', label: 'Card', key: 'K', icon: RectangleHorizontal },
  { tool: 'pen', label: 'Pen', key: 'P', icon: Pencil, badge: true },
  { tool: 'table', label: 'Table', key: 'B', icon: TableIcon },
  { tool: 'embed', label: 'Embed link', key: 'E', icon: LinkIcon },
  { tool: 'file', label: 'File', key: 'U', icon: FileIcon },
  { tool: 'frame', label: 'Frame', key: 'F', icon: Frame },
  { tool: 'connector', label: 'Connector', key: 'C', icon: Spline },
  { tool: 'comment', label: 'Comment', key: 'X', icon: MessageSquare },
];

/** The tool dock (mockup `.bd-dock`): a vertical toolbar on the left edge of the canvas. */
export function Dock({ ui }: { ui: BoardUi }) {
  const { tool, readOnly, canComment } = useBoardUiState(ui);
  return (
    <div
      data-bd-ui=""
      data-slot="dock"
      role="toolbar"
      aria-label="Tools"
      aria-orientation="vertical"
      className="bd-dock absolute top-1/2 left-3.5 z-10 flex -translate-y-1/2 flex-col gap-0.5 rounded-lg border border-line bg-surface p-[5px] shadow-md"
    >
      {DOCK_TOOLS.map((entry) => (
        <button
          key={entry.tool}
          type="button"
          aria-label={entry.label}
          aria-pressed={tool === entry.tool}
          title={`${entry.label} (${entry.key})`}
          disabled={readOnly && entry.tool !== 'hand' && !(canComment && entry.tool === 'comment')}
          onClick={() => {
            ui.setTool(entry.tool);
          }}
          className="bd-tool group relative grid size-[34px] cursor-pointer place-items-center rounded-lg text-fg-2 hover:bg-hover hover:text-fg disabled:cursor-default disabled:opacity-35 disabled:hover:bg-transparent aria-pressed:bg-accent-soft aria-pressed:text-accent-ink"
        >
          <Icon icon={entry.icon} size={18} />
          {entry.badge === true && (
            <span
              aria-hidden="true"
              className="bd-key absolute right-0.5 bottom-px font-mono text-[8.5px]/none font-semibold text-fg-3 group-aria-pressed:text-accent-ink"
            >
              {entry.key}
            </span>
          )}
        </button>
      ))}
      <FrameTemplateMenu ui={ui} />
    </div>
  );
}
