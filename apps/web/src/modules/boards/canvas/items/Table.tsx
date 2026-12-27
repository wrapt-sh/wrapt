import {
  clipChars,
  DEFAULT_COL_WIDTH,
  fitWidths,
  MAX_CELL_CHARS,
  normalizeCells,
  setCell,
} from '@wrapt/board-engine';
import { useRef, useState } from 'react';
import { useBoardUiOptional, useBoardWritable } from '../ui-hooks';
import { ItemBox, type ItemViewProps } from './Item';

interface CellAt {
  row: number;
  col: number;
}

/**
 * The input a cell turns into on a double click (the canvas leaves `data-bd-editor` to the
 * browser). Enter or leaving the cell saves, Escape throws the edit away; either way it ends once.
 */
function CellInput({
  initial,
  onDone,
}: {
  initial: string;
  /** The new text, or undefined when the edit was cancelled. */
  onDone: (text: string | undefined) => void;
}) {
  const finished = useRef(false);
  const finish = (text: string | undefined): void => {
    if (finished.current) return;
    finished.current = true;
    onDone(text);
  };
  return (
    <input
      data-bd-editor=""
      // eslint-disable-next-line jsx-a11y/no-autofocus -- the cell was just opened for editing
      autoFocus
      aria-label="Cell text"
      defaultValue={initial}
      // UTF-16 units: a cell holds 500 code points, which may be two units each
      maxLength={MAX_CELL_CHARS * 2}
      className="size-full bg-accent-soft px-2.5 text-[13px] text-fg shadow-[inset_0_0_0_2px_var(--accent)] outline-none"
      onFocus={(event) => {
        event.currentTarget.select();
      }}
      onKeyDown={(event) => {
        if (event.key === 'Enter') {
          event.preventDefault();
          finish(event.currentTarget.value);
        } else if (event.key === 'Escape') {
          event.preventDefault();
          finish(undefined);
        }
        event.stopPropagation();
      }}
      onBlur={(event) => {
        finish(event.currentTarget.value);
      }}
    />
  );
}

/**
 * A table (mockup `.bi-table`): rows of plain-text cells in a fixed-layout grid, the first row a
 * header unless `s.header` is false. Column widths are relative weights (`d.widths`), so a resize
 * scales them. A double click on a cell edits it in place; the text is written once, as one undo
 * step, when the edit ends.
 */
export function Table(view: ItemViewProps) {
  const { item } = view;
  const ui = useBoardUiOptional();
  const writable = useBoardWritable() && !item.lock;
  const [editing, setEditing] = useState<CellAt | null>(null);
  const cells = normalizeCells(item.d['cells']);
  const cols = cells[0]?.length ?? 1;
  const weights = fitWidths(item.d['widths'], cols, DEFAULT_COL_WIDTH);
  const total = weights.reduce((sum, weight) => sum + weight, 0) || 1;
  const header = item.s['header'] !== false;

  const finish = (at: CellAt, text: string | undefined): void => {
    setEditing(null);
    if (text === undefined || ui === null) return;
    const next = clipChars(text.trim(), MAX_CELL_CHARS);
    if (next === (cells[at.row]?.[at.col] ?? '')) return;
    if (!setCell(ui.session.store, item.id, at.row, at.col, next)) {
      ui.options.notify?.('Could not save the cell', 'The table text limit is reached.');
    }
  };

  return (
    <ItemBox
      view={view}
      type="table"
      label="Table"
      className="overflow-hidden rounded-md border border-line-2 bg-surface shadow-sm"
    >
      <table className="bi-tbl size-full table-fixed border-collapse text-[13px] text-fg">
        <colgroup>
          {weights.map((weight, col) => (
            <col key={col} style={{ width: `${String((weight / total) * 100)}%` }} />
          ))}
        </colgroup>
        <tbody>
          {cells.map((row, rowIndex) => (
            <tr key={rowIndex}>
              {row.map((text, col) => {
                const Cell = rowIndex === 0 && header ? 'th' : 'td';
                const at = { row: rowIndex, col };
                const open = editing?.row === rowIndex && editing.col === col;
                return (
                  <Cell
                    key={col}
                    role="gridcell"
                    data-cell={`${String(rowIndex)}|${String(col)}`}
                    className={`overflow-hidden border border-line p-0 text-left whitespace-nowrap ${
                      rowIndex === 0 ? 'border-t-0' : ''
                    } ${col === 0 ? 'border-l-0' : ''} ${col === cols - 1 ? 'border-r-0' : ''} ${
                      rowIndex === cells.length - 1 ? 'border-b-0' : ''
                    } ${
                      rowIndex === 0 && header
                        ? 'bg-sunken text-[12.5px] font-semibold text-fg-2'
                        : ''
                    }`}
                    onDoubleClick={(event) => {
                      if (!writable) return;
                      event.stopPropagation();
                      setEditing(at);
                    }}
                  >
                    {open ? (
                      <CellInput
                        initial={text}
                        onDone={(next) => {
                          finish(at, next);
                        }}
                      />
                    ) : (
                      <div className="truncate px-2.5">{text}</div>
                    )}
                  </Cell>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </ItemBox>
  );
}
