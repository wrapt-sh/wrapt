import { Button, Icon } from '@wrapt/ui';
import { MessageCircle, Paperclip, Smile } from 'lucide-react';
import { type ReactElement, type ReactNode } from 'react';
import { RenameField } from './RenameField';

export const TITLE_FIELD_ID = 'notes-page-title';

const TOOL =
  'h-auto gap-1.5 rounded-md px-2 py-1 text-[13.5px] font-normal text-fg-3 hover:bg-hover hover:text-fg-2';

/**
 * The top of the page column (mockup `.page-icon`, `.page-tools`, `.page-title`): the page icon
 * (64 px) when set, the tools that appear while the pointer is over the page (Add icon, Attach
 * to…, Add comment), and the 40 px bold title. An "Untitled" page shows an empty field with the
 * placeholder "New page" (UI5 D9); clearing the title saves "Untitled".
 */
export function PageHeader({
  title,
  icon,
  iconSlot,
  writable,
  trashed,
  selectTitle,
  onSaveTitle,
  onAddIcon,
  onAttach,
  onComment,
}: {
  title: string;
  icon: string | null;
  /** The icon button (or its popover); the screen owns the popover state. */
  iconSlot: ReactElement | null;
  writable: boolean;
  trashed: boolean;
  selectTitle: boolean;
  onSaveTitle: (title: string) => void;
  onAddIcon: () => void;
  onAttach: () => void;
  onComment: () => void;
}): ReactNode {
  const editable = writable && !trashed;
  return (
    <>
      {iconSlot}
      {!trashed && (
        <div
          role="group"
          aria-label="Page tools"
          className="-ml-2 mb-1.5 flex flex-wrap gap-0.5 opacity-0 transition-opacity duration-150 focus-within:opacity-100 group-hover/page:opacity-100"
        >
          {editable && icon === null && (
            <Button variant="ghost" size="sm" className={TOOL} onClick={onAddIcon}>
              <Icon icon={Smile} size={14} />
              Add icon
            </Button>
          )}
          {editable && (
            <Button variant="ghost" size="sm" className={TOOL} onClick={onAttach}>
              <Icon icon={Paperclip} size={14} />
              Attach to…
            </Button>
          )}
          <Button variant="ghost" size="sm" className={TOOL} onClick={onComment}>
            <Icon icon={MessageCircle} size={14} />
            Add comment
          </Button>
        </div>
      )}
      <RenameField
        id={TITLE_FIELD_ID}
        value={title === 'Untitled' ? '' : title}
        label="Page title"
        placeholder="New page"
        emptyValue="Untitled"
        multiline
        disabled={!editable}
        selectOnMount={selectTitle}
        className="m-0 min-w-0 rounded-sm border-0 bg-transparent px-0 pt-0.5 pb-1.5 text-[40px] leading-[1.15] max-md:text-[26px] font-bold tracking-[-0.03em] text-fg shadow-none outline-none placeholder:text-fg-3 placeholder:opacity-45 disabled:opacity-100"
        onSave={onSaveTitle}
      />
    </>
  );
}
