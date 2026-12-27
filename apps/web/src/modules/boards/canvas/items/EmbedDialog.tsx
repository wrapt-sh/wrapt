import { Button } from '@wrapt/ui';
import { useState, type SubmitEvent } from 'react';
import type { BoardUi, EmbedDialogState } from '../board-ui';
import { useEmbedDialog } from '../ui-hooks';

function close(ui: BoardUi): void {
  ui.embedDialog.set(null);
  document.querySelector<HTMLElement>('[data-slot="board-canvas"]')?.focus({ preventScroll: true });
}

function LinkForm({ ui, dialog }: { ui: BoardUi; dialog: EmbedDialogState }) {
  const [value, setValue] = useState(dialog.mode === 'edit' ? dialog.url : '');
  const editing = dialog.mode === 'edit';
  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    const done =
      dialog.mode === 'edit' ? ui.editEmbedUrl(dialog.id, value) : ui.addEmbed(value, dialog.at);
    // A link that is not http or https was told to the person; the dialog stays for a correction.
    if (done === false || done === undefined) return;
    close(ui);
  };
  return (
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- Escape closes the dialog
    <form
      data-bd-ui=""
      data-slot="embed-dialog"
      role="dialog"
      aria-label={editing ? 'Edit link' : 'Embed link'}
      className="absolute top-3.5 left-1/2 z-[11] flex w-[min(420px,calc(100%-28px))] -translate-x-1/2 flex-col gap-2 rounded-lg border border-line bg-surface p-3 shadow-md"
      onSubmit={submit}
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          event.preventDefault();
          event.stopPropagation();
          close(ui);
        }
      }}
    >
      <label htmlFor="bd-embed-url" className="text-[12.5px] font-medium text-fg-2">
        {editing ? 'Link URL' : 'Paste a link to embed'}
      </label>
      <input
        id="bd-embed-url"
        // eslint-disable-next-line jsx-a11y/no-autofocus -- the person just asked for this field
        autoFocus
        type="text"
        inputMode="url"
        autoComplete="off"
        spellCheck={false}
        value={value}
        placeholder="https://"
        className="h-8 min-w-0 rounded-md border border-line-control bg-surface px-2.5 text-md text-fg outline-none focus-visible:border-accent"
        onChange={(event) => {
          setValue(event.target.value);
        }}
      />
      <div className="flex items-center justify-end gap-1.5">
        <span className="mr-auto text-[11.5px] text-fg-3">
          {editing ? 'The preview is cleared.' : 'The server reads the page title for the card.'}
        </span>
        <Button
          type="button"
          variant="ghost"
          onClick={() => {
            close(ui);
          }}
        >
          Cancel
        </Button>
        <Button type="submit" disabled={value.trim() === ''}>
          {editing ? 'Save' : 'Add'}
        </Button>
      </div>
    </form>
  );
}

/**
 * The link dialog of the Embed link tool (the mockup asks for it with a prompt) and of the item
 * menu's Edit URL. Adding places the card, and placing it asks the server for the link's preview
 * once, because the person asked for this card.
 */
export function EmbedDialog({ ui }: { ui: BoardUi }) {
  const dialog = useEmbedDialog(ui);
  if (dialog === null) return null;
  const key = dialog.mode === 'edit' ? dialog.id : 'new';
  return <LinkForm key={key} ui={ui} dialog={dialog} />;
}
