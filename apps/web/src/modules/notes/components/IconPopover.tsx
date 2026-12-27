import {
  Button,
  Input,
  Popover,
  PopoverContent,
  PopoverDescription,
  PopoverTitle,
  PopoverTrigger,
} from '@wrapt/ui';
import { useId, useState, type SyntheticEvent, type ReactElement } from 'react';
import { graphemeCount, usePatchNote } from '../patch';

/**
 * "Change icon" (WK2b D5): a popover with one input that takes one emoji (one grapheme cluster),
 * or nothing to remove the icon. Mounted while open; `trigger` is the element it anchors to.
 */
export default function IconPopover({
  noteKey,
  icon,
  trigger,
  onClose,
}: {
  noteKey: string;
  icon: string | null;
  trigger: ReactElement;
  onClose: () => void;
}) {
  const patch = usePatchNote(noteKey);
  const [draft, setDraft] = useState(icon ?? '');
  const [invalid, setInvalid] = useState(false);
  const messageId = useId();

  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    const value = draft.trim();
    if (graphemeCount(value) > 1) {
      setInvalid(true);
      return;
    }
    const next = value === '' ? null : value;
    if (next !== icon) patch.mutate({ icon: next });
    onClose();
  };

  return (
    <Popover
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <PopoverTrigger render={trigger} />
      <PopoverContent>
        <PopoverTitle>Change icon</PopoverTitle>
        <PopoverDescription>One emoji. Leave it empty to remove the icon.</PopoverDescription>
        <form onSubmit={submit} className="flex flex-col gap-2">
          <Input
            aria-label="Icon"
            value={draft}
            aria-invalid={invalid || undefined}
            aria-describedby={invalid ? messageId : undefined}
            autoComplete="off"
            onChange={(event) => {
              setDraft(event.target.value);
              setInvalid(false);
            }}
            onKeyDown={(event) => {
              event.stopPropagation();
            }}
          />
          {invalid && (
            <p id={messageId} role="alert" className="text-sm text-bad-ink">
              Use a single emoji.
            </p>
          )}
          <div className="flex justify-end gap-2">
            <Button type="button" size="sm" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" size="sm" variant="primary">
              Save
            </Button>
          </div>
        </form>
      </PopoverContent>
    </Popover>
  );
}
