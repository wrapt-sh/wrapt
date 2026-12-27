import { Icon, Menu, MenuContent, MenuItem, MenuTrigger } from '@wrapt/ui';
import { FileText, MoreHorizontal } from 'lucide-react';
import { NOTE_TEMPLATES, STARTER_TEMPLATES, type NoteTemplate } from '../templates';

const CHIP =
  'inline-flex h-[34px] items-center gap-[7px] rounded-[17px] bg-sunken text-[14px] font-medium text-fg hover:bg-hover';

/**
 * "Get started with" (mockup `.starter`): sticky at the bottom of an empty page, four template
 * chips and a "···" menu of all of them (UI5 D10). The screen decides when it shows.
 */
export function TemplateStarter({ onPick }: { onPick: (template: NoteTemplate) => void }) {
  return (
    <div
      aria-label="Page templates"
      role="group"
      className="sticky bottom-0 z-[2] mt-auto bg-[linear-gradient(transparent,var(--bg)_40%)] pt-7 pb-6"
    >
      <div className="mx-auto flex max-w-[804px] flex-col gap-2.5 px-12 text-[13px] max-[640px]:px-5">
        <div className="text-fg-3">Get started with</div>
        <div className="flex flex-wrap gap-2">
          {STARTER_TEMPLATES.map((template) => (
            <button
              key={template.name}
              type="button"
              className={`${CHIP} px-3.5`}
              onClick={() => {
                onPick(template);
              }}
            >
              <Icon icon={FileText} size={14} />
              {template.name}
            </button>
          ))}
          <Menu>
            <MenuTrigger aria-label="All templates" className={`${CHIP} w-[34px] justify-center`}>
              <Icon icon={MoreHorizontal} size={14} />
            </MenuTrigger>
            <MenuContent side="top" align="start">
              {NOTE_TEMPLATES.map((template) => (
                <MenuItem
                  key={template.name}
                  onClick={() => {
                    onPick(template);
                  }}
                >
                  {template.name}
                </MenuItem>
              ))}
            </MenuContent>
          </Menu>
        </div>
      </div>
    </div>
  );
}
