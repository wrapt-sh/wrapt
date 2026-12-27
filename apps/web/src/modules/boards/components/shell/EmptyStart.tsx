import { Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { PanelsTopLeft } from 'lucide-react';
import { useBoardActions } from '../../actions';
import { BLANK_ID } from '../../list-model';
import { templatesQuery } from '../../requests';
import { useStoreChange } from '../../canvas/store-hooks';
import type { BoardUi } from '../../canvas/board-ui';

/** The most chips the row shows (mockup: five). */
const MAX_CHIPS = 5;

const CHIP =
  'inline-flex h-[34px] cursor-pointer items-center gap-[7px] rounded-[17px] bg-sunken px-3.5 text-[14px] font-medium text-fg hover:bg-hover disabled:cursor-default disabled:opacity-60';

/**
 * The empty board's "Start with" row (mockup `.bd-empty`): chips for the first templates. The
 * mockup's chips lay a template onto the open board; the template's items are not in the REST
 * contract (the picker gets previews only), so a chip here makes a new board from the template and
 * opens it, as the picker's "Use template" does. Shown while the synced board has no item.
 */
export function EmptyStart({ ui, enabled }: { ui: BoardUi; enabled: boolean }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  const templates = useQuery(templatesQuery());
  const actions = useBoardActions();
  const chips = (templates.data?.items ?? []).filter((t) => t.id !== BLANK_ID).slice(0, MAX_CHIPS);
  if (!enabled || store.sortedItems().length > 0 || chips.length === 0) return null;
  return (
    <div
      data-bd-ui=""
      data-slot="empty-start"
      className="bd-empty absolute bottom-20 left-1/2 z-[9] flex -translate-x-1/2 flex-col items-center gap-2.5 text-[13px]"
    >
      <div className="text-fg-3">Start with</div>
      <div role="group" aria-label="Templates" className="flex flex-wrap justify-center gap-2">
        {chips.map((template) => (
          <button
            key={template.id}
            type="button"
            className={CHIP}
            disabled={actions.createPending || actions.writeState.disabled}
            onClick={() => {
              actions.createBoard({ template: template.id });
            }}
          >
            <Icon icon={PanelsTopLeft} size={14} />
            {template.title}
          </button>
        ))}
      </div>
    </div>
  );
}
