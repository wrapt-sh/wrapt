import type { BoardTemplate } from '../../types';
import { BoardThumb } from './BoardThumb';

/**
 * A template of the Templates tab (mockup `.bd-card` with `bd-use-template`): the whole card is
 * one button that makes a board from the template and opens it.
 */
export function TemplateCard({
  template,
  onUse,
  disabled,
}: {
  template: BoardTemplate;
  onUse: (template: BoardTemplate) => void;
  disabled?: boolean | undefined;
}) {
  return (
    <button
      type="button"
      data-slot="template-card"
      disabled={disabled === true}
      onClick={() => {
        onUse(template);
      }}
      className="flex cursor-pointer flex-col overflow-hidden rounded-md border border-line bg-surface text-left shadow-sm hover:border-line-2 hover:shadow-md disabled:cursor-default disabled:opacity-60"
    >
      <BoardThumb preview={template.preview} fileId={template.thumbnail_file_id} />
      <span className="flex flex-col gap-1.5 px-3 pt-2.5 pb-3">
        <b className="truncate text-[13.5px] font-semibold">{template.title}</b>
        <span className="text-xs text-fg-3">
          {template.kind === 'company' ? 'Company template' : 'Built-in template'}
        </span>
      </span>
    </button>
  );
}
