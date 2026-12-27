import { Link } from '@tanstack/react-router';
import type { CSSProperties, MouseEvent } from 'react';
import { usePatchNote } from '../patch';
import { isHeading, type ItemRow, type PageRow, type StatusRow, type TreeRow } from '../tree-model';
import { LazyIconPopover as IconPopover } from './LazyIconPopover';
import { PageIcon } from './PageIcon';
import { RenameField } from './RenameField';
import type { RowAction } from './row-action';
import { RowMenuButton } from './RowMenuButton';
import { Chevron, SectionHead, TeamspaceLine } from './TreeHeads';

export type { RowAction } from './row-action';

export const rowDomId = (id: string): string => `notes-tree-row-${id}`;

const INDENT = 14;
/** Where a row's text starts: level 2 sits at the edge, under its section's heading. */
const indentOf = (level: number): number => 8 + Math.max(0, level - 2) * INDENT;

/**
 * A row's pitch in pixels: the mockup's `button.pg` is 29 px high with the group's 1 px gap. A
 * section's heading (`.nsb-h`) is 22 px with 2 px under it; the 14 px between sections is extra.
 */
export const ROW_HEIGHT = 30;
export const HEAD_HEIGHT = 24;
export const pitchOf = (row: TreeRow): number => (isHeading(row) ? HEAD_HEIGHT : ROW_HEIGHT);

export interface TreeItemProps {
  row: ItemRow;
  title: string;
  /** The row's accessible name. */
  label: string;
  active: boolean;
  current: boolean;
  /** The caller may change the page, or add to the space, and writes are allowed right now. */
  canWrite: boolean;
  /** The same for the page's place: move, order, trash. Null without a role in its space. */
  canMove: boolean | null;
  disabledReason: string | null;
  editing: 'rename' | 'icon' | null;
  start: number;
  size: number;
  /** Phone (OS3e): a flat item of the horizontal strip, laid out by flex, not positioned. */
  strip?: boolean;
  onClick: (event: MouseEvent<HTMLElement>) => void;
  onToggle: () => void;
  onAction: (action: RowAction) => void;
  onEditDone: () => void;
}

export function TreeItem(props: TreeItemProps) {
  const { row, label, active, current, start, size } = props;
  // A section after the first has the mockup's 14 px gap above it, inside its slot; every row leaves
  // the group's 1 px gap below it.
  const heading = isHeading(row);
  const pitch = pitchOf(row);
  const gap = Math.max(0, size - pitch);
  const style: CSSProperties = props.strip
    ? { height: pitch - 1 }
    : {
        position: 'absolute',
        top: 0,
        left: 0,
        right: 0,
        height: size - gap - 1,
        transform: `translateY(${String(start + gap)}px)`,
      };
  const head = {
    canAdd: props.canWrite,
    disabledReason: props.disabledReason,
    onAdd: () => {
      props.onAction('new-subpage');
    },
    onToggle: props.onToggle,
    strip: props.strip ?? false,
  };
  return (
    // Keys are handled by the tree container (aria-activedescendant); the row only takes clicks.
    // eslint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/interactive-supports-focus
    <div
      id={rowDomId(row.id)}
      role="treeitem"
      aria-label={label}
      aria-level={row.level}
      aria-setsize={row.setSize}
      aria-posinset={row.posInSet}
      aria-expanded={row.expandable ? row.expanded : undefined}
      aria-current={current ? 'page' : undefined}
      aria-selected={current}
      data-active={active || undefined}
      style={style}
      className={`group/row rounded-sm ${props.strip ? 'flex-none whitespace-nowrap' : ''} text-md text-fg-2 select-none group-focus-visible/tree:data-active:[box-shadow:var(--ring-focus)] ${
        // A heading is an eyebrow label, not a button: no hover or active fill (its --fg-3 text would
        // lose contrast on it); the other rows take the mockup's hover and current looks.
        heading
          ? ''
          : 'hover:bg-hover hover:text-fg data-active:bg-hover data-active:text-fg aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-[inset_0_0_0_1px_var(--line)] aria-[current=page]:data-active:bg-surface'
      }`}
      onClick={(event) => {
        props.onClick(event);
        if (row.kind !== 'page' && !(event.target as HTMLElement).closest('button,a,input')) {
          props.onToggle();
        }
      }}
    >
      {row.kind === 'page' ? (
        <PageLine {...props} row={row} />
      ) : row.kind === 'space' && !heading ? (
        <TeamspaceLine {...head} row={row} />
      ) : (
        <SectionHead {...head} row={row} />
      )}
    </div>
  );
}

function PageLine({
  row,
  title,
  canWrite,
  canMove,
  disabledReason,
  editing,
  onAction,
  onToggle,
  onEditDone,
  strip = false,
}: TreeItemProps & { row: PageRow }) {
  const { node } = row;
  const iconCell = <PageIcon icon={node.icon} />;
  return (
    <div
      className="flex h-full items-center gap-2 pr-1"
      style={{ paddingLeft: strip ? 8 : indentOf(row.level) }}
    >
      {editing === 'icon' ? (
        <IconPopover noteKey={node.key} icon={node.icon} trigger={iconCell} onClose={onEditDone} />
      ) : (
        iconCell
      )}
      {editing === 'rename' ? (
        <RenameTitle noteKey={node.key} title={node.title} onDone={onEditDone} />
      ) : (
        <Link
          to="/notes/$key"
          params={{ key: node.key }}
          tabIndex={-1}
          className="min-w-0 flex-1 truncate"
        >
          {node.title}
        </Link>
      )}
      {/* The arrow is last, in one column with the teamspaces' (mockup `.nsb-a`). */}
      <span className="flex shrink-0 items-center">
        <RowMenuButton
          title={title}
          canWrite={canWrite}
          canMove={canMove}
          disabledReason={disabledReason}
          canUp={row.prevKey !== null}
          canDown={row.nextKey !== null}
          onAction={onAction}
        />
        {row.expandable && <Chevron expanded={row.expanded} onToggle={onToggle} />}
      </span>
    </div>
  );
}

function RenameTitle({
  noteKey,
  title,
  onDone,
}: {
  noteKey: string;
  title: string;
  onDone: () => void;
}) {
  const patch = usePatchNote(noteKey);
  return (
    <RenameField
      value={title}
      label={`Rename ${title}`}
      selectOnMount
      className="h-control-sm"
      onSave={(next) => {
        patch.mutate({ title: next });
      }}
      onDone={onDone}
    />
  );
}

export function StatusLine({ row }: { row: StatusRow }) {
  return (
    <div
      style={{ paddingLeft: indentOf(row.level) }}
      className="flex h-full items-center text-sm text-fg-2"
    >
      {row.text}
    </div>
  );
}
