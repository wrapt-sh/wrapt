import { Button, Icon } from '@wrapt/ui';
import { ChevronDown, ChevronRight, Lock, Plus } from 'lucide-react';
import { SHARED_ID, type SectionRow, type SpaceRow } from '../tree-model';
import { SpaceIcon } from './SpaceIcon';

/*
 * The rows of the tree that are not pages (mockup `.nsb-h` and `.nsb-r.tsr`): the heading of a
 * section (Teamspaces, Shared, Private) and a teamspace. Their buttons are for the pointer; the tree is one
 * tab stop and takes the keys, so nothing here is tabbable.
 */

/** Hidden until the row is pointed at or active, and always shown where nothing can hover. */
const ON_ROW =
  'opacity-0 [@media(hover:none)]:opacity-100 group-hover/row:opacity-100 group-focus-visible/tree:group-data-active/row:opacity-100';

function AddButton({
  label,
  disabled,
  title,
  onClick,
}: {
  label: string;
  disabled: boolean;
  title: string | null;
  onClick: () => void;
}) {
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      tabIndex={-1}
      aria-label={label}
      disabled={disabled}
      title={title ?? label}
      className="size-5 min-w-0 shrink-0 text-fg-3"
      onClick={(event) => {
        event.stopPropagation();
        onClick();
      }}
    >
      <Icon icon={Plus} size={14} />
    </Button>
  );
}

/** The arrow that says whether the row is open; a click on it toggles, as one on the row does. */
export function Chevron({
  expanded,
  onToggle,
  className,
}: {
  expanded: boolean;
  onToggle: () => void;
  className?: string;
}) {
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-hidden="true"
      className={`inline-grid size-5 shrink-0 place-items-center rounded-[5px] text-fg-3 hover:bg-hover hover:text-fg ${className ?? ''}`}
      onClick={(event) => {
        event.stopPropagation();
        onToggle();
      }}
    >
      <Icon icon={expanded ? ChevronDown : ChevronRight} size={14} />
    </button>
  );
}

export interface HeadProps {
  /** The caller may add here and writes are allowed right now. */
  canAdd: boolean;
  disabledReason: string | null;
  onAdd: () => void;
  onToggle: () => void;
  /** Phone strip: the chip keeps its full name, the strip scrolls instead. */
  strip: boolean;
}

/** A section's heading: the eyebrow label, the arrow and one button. Nothing is added to Shared. */
export function SectionHead({
  row,
  canAdd,
  disabledReason,
  onAdd,
  onToggle,
  strip,
}: HeadProps & { row: SectionRow | SpaceRow }) {
  const title = row.kind === 'section' ? row.title : row.space.name;
  return (
    <div className="flex h-full items-center pr-1 pb-0.5 pl-2">
      <span
        className={`${strip ? 'shrink-0 whitespace-nowrap' : 'min-w-0 truncate'} text-2xs font-medium tracking-eyebrow text-fg-3 uppercase`}
      >
        {title}
      </span>
      <Chevron
        expanded={row.expanded}
        onToggle={onToggle}
        className={`hover:bg-transparent ${row.expanded ? ON_ROW : ''}`}
      />
      {!strip && <span className="flex-1" />}
      {row.id !== SHARED_ID && (
        <AddButton
          label={row.kind === 'section' ? 'New teamspace' : `New page in ${title}`}
          disabled={!canAdd}
          title={disabledReason}
          onClick={onAdd}
        />
      )}
    </div>
  );
}

/** A teamspace: its icon and name, a lock when only its members see it, "New page in", the arrow. */
export function TeamspaceLine({
  row,
  canAdd,
  disabledReason,
  onAdd,
  onToggle,
  strip,
}: HeadProps & { row: SpaceRow }) {
  const { space } = row;
  return (
    <div className="flex h-full items-center gap-2 pr-1 pl-2">
      <SpaceIcon name={space.name} icon={space.icon} />
      <span className="flex min-w-0 flex-1 items-center gap-1.5">
        <span
          data-space-name=""
          className={strip ? 'shrink-0 whitespace-nowrap' : 'min-w-0 truncate'}
        >
          {space.name}
        </span>
        {space.kind === 'restricted' && (
          <span className="shrink-0 text-fg-3" title="Restricted: only its members">
            <Icon icon={Lock} size={12} />
          </span>
        )}
      </span>
      <span className="flex shrink-0 items-center">
        {/* On the wrapper: the button's own disabled look (half opacity) would show at rest. */}
        <span className={`flex ${ON_ROW}`}>
          <AddButton
            label={`New page in ${space.name}`}
            disabled={!canAdd}
            title={disabledReason}
            onClick={onAdd}
          />
        </span>
        <Chevron expanded={row.expanded} onToggle={onToggle} />
      </span>
    </div>
  );
}
