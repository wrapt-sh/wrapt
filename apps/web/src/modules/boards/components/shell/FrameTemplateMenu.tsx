import { PORTABLE_FORMAT } from '@wrapt/board-engine';
import { Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { LayoutDashboard, LayoutTemplate } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { notify } from '@/shell/sdk';
import type { BoardUi } from '../../canvas/board-ui';
import { useBoardUiState } from '../../canvas/ui-hooks';
import { errorDetail } from '../../errors';
import { frameTemplatesQuery, getTemplateItems } from '../../requests';
import type { BoardTemplate } from '../../types';

type Rec = Record<string, unknown>;

function isRec(value: unknown): value is Rec {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * The template document made safe to paste: the server's REST items may lack `s`, `d` and `text`,
 * which the portable format requires. Throws when the document is not a board payload.
 */
function normaliseTemplate(document: unknown): { format: unknown; items: Rec[] } & Rec {
  if (
    !isRec(document) ||
    document['format'] !== PORTABLE_FORMAT ||
    !Array.isArray(document['items'])
  ) {
    throw new Error('The template is not a board payload.');
  }
  const items = (document['items'] as unknown[]).map((raw) => {
    if (!isRec(raw)) throw new Error('The template has an item that is not an object.');
    return { ...raw, s: raw['s'] ?? {}, d: raw['d'] ?? {}, text: raw['text'] ?? '' };
  });
  return { ...document, format: document['format'], items };
}

interface Bounds {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** The box of the world-space roots (no parent) that pass `keep`, as the engine's paste reads it. */
function rootBox(items: Rec[], keep: (item: Rec) => boolean): Bounds | undefined {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const item of items) {
    const { x, y, w, h, p } = item;
    if (p !== undefined && p !== null) continue;
    if (typeof x !== 'number' || typeof y !== 'number') continue;
    if (typeof w !== 'number' || typeof h !== 'number') continue;
    if (!keep(item)) continue;
    minX = Math.min(minX, x);
    minY = Math.min(minY, y);
    maxX = Math.max(maxX, x + w);
    maxY = Math.max(maxY, y + h);
  }
  if (!Number.isFinite(minX) || !Number.isFinite(minY)) return undefined;
  return { x: minX, y: minY, w: maxX - minX, h: maxY - minY };
}

/**
 * The anchor to hand the paste so the template's own items (connectors left out, their stored
 * rectangles may be zero or stale) end up centred on `centre`. The engine centres on the box of
 * all roots, so the anchor is moved by the difference between the two boxes.
 */
function pasteAnchor(items: Rec[], centre: { x: number; y: number }): { x: number; y: number } {
  const all = rootBox(items, () => true);
  const own = rootBox(items, (item) => item['t'] !== 'connector') ?? all;
  if (!all || !own) return centre;
  return {
    x: centre.x + (all.x + all.w / 2 - (own.x + own.w / 2)),
    y: centre.y + (all.y + all.h / 2 - (own.y + own.h / 2)),
  };
}

/**
 * Reads a frame template's portable JSON and pastes it at the middle of the view through the
 * board's paste path: new ids, references rewritten, one transaction and one undo step, the new
 * frame selected. A failure (the template cannot be read, or the board refuses its items) is told
 * to the person and changes nothing.
 */
export async function insertFrameTemplate(ui: BoardUi, template: BoardTemplate): Promise<boolean> {
  const key = template.ref ?? template.id;
  try {
    const document = normaliseTemplate(await getTemplateItems(key));
    if (ui.state.get().readOnly) return false;
    const store = ui.session.store;
    const before = store.sortedItems().length;
    ui.pasteText(JSON.stringify(document), pasteAnchor(document.items, ui.centre()));
    if (store.sortedItems().length <= before) {
      throw new Error('The board could not take the template.');
    }
    return true;
  } catch (failure) {
    notify({
      title: `Could not insert “${template.title}”`,
      description: errorDetail(failure, 'Try again in a moment.'),
    });
    return false;
  }
}

const ITEM =
  'flex w-full cursor-default items-center gap-2 rounded-sm px-2 py-1.5 text-left text-md text-fg select-none hover:bg-hover focus-visible:bg-hover focus-visible:outline-none';

/** The saved frame templates (mockup `.bd-ftm`): names with their category, or the empty state. */
function FrameTemplateList({ ui, onDone }: { ui: BoardUi; onDone: () => void }) {
  const templates = useQuery(frameTemplatesQuery());
  const items = templates.data?.items ?? [];
  return (
    <>
      <div className="px-2 pt-1 pb-1.5 text-sm font-medium text-fg-3">Frame templates</div>
      {items.map((template) => (
        <button
          key={template.id}
          type="button"
          role="menuitem"
          className={ITEM}
          onClick={() => {
            onDone();
            void insertFrameTemplate(ui, template);
          }}
        >
          <Icon icon={LayoutDashboard} size={14} className="text-fg-3" />
          <span className="flex min-w-0 flex-col items-start">
            <b className="max-w-full truncate font-semibold">{template.title}</b>
            <span className="text-sm text-fg-3">{template.category}</span>
          </span>
        </button>
      ))}
      {templates.isSuccess && items.length === 0 && (
        <p className="px-2.5 py-3.5 text-sm text-fg-3">
          No frame templates yet. Right-click a frame and choose Save as template.
        </p>
      )}
      {templates.isPending && <p className="px-2.5 py-3.5 text-sm text-fg-3">Loading…</p>}
      {templates.isError && (
        <p role="alert" className="px-2.5 py-3.5 text-sm text-bad-ink">
          Could not load the frame templates.
        </p>
      )}
    </>
  );
}

/**
 * The Frame templates button of the dock and its menu (mockup `bd-ftm`): lists the company's
 * saved frame templates and inserts the chosen one at the middle of the view. Editors only; the
 * list is read when the menu opens.
 */
export function FrameTemplateMenu({ ui }: { ui: BoardUi }) {
  const { readOnly } = useBoardUiState(ui);
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const shown = open && !readOnly;

  useEffect(() => {
    if (!shown) return;
    const onPointerDown = (event: PointerEvent): void => {
      if (event.target instanceof Node && ref.current?.contains(event.target)) return;
      setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [shown]);

  return (
    <div ref={ref} className="contents">
      <span aria-hidden="true" className="mx-1.5 my-1 h-px self-stretch bg-line" />
      <button
        type="button"
        aria-label="Frame templates"
        aria-haspopup="menu"
        aria-expanded={shown}
        title="Frame templates"
        disabled={readOnly}
        onClick={() => {
          setOpen((was) => !was);
        }}
        className="bd-tool relative grid size-[34px] cursor-pointer place-items-center rounded-lg text-fg-2 hover:bg-hover hover:text-fg disabled:cursor-default disabled:opacity-35 disabled:hover:bg-transparent aria-expanded:bg-accent-soft aria-expanded:text-accent-ink"
      >
        <Icon icon={LayoutTemplate} size={18} />
      </button>
      {shown && (
        <div
          data-bd-ui=""
          role="menu"
          aria-label="Frame templates"
          className="bd-ftm absolute bottom-0 left-[calc(100%+8px)] z-20 flex max-w-[300px] min-w-[240px] flex-col rounded-[10px] border border-line bg-surface p-[5px] shadow-md"
        >
          <FrameTemplateList
            ui={ui}
            onDone={() => {
              setOpen(false);
            }}
          />
        </div>
      )}
    </div>
  );
}
