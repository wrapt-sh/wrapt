import { Button, Textarea } from '@wrapt/ui';
import { useId, useState } from 'react';
import type { WriteResult } from '../hooks/useMeetingWrites';

/**
 * The inline editor of the summary: the Markdown in a text area, Save and Cancel. A failed save
 * (a 412 when the meeting changed under the person) keeps their text.
 */
export function SummaryEditor({
  initial,
  busy,
  onSave,
  onCancel,
}: {
  initial: string;
  busy: boolean;
  onSave: (markdown: string) => Promise<WriteResult>;
  onCancel: () => void;
}) {
  const id = useId();
  const [draft, setDraft] = useState(initial);
  return (
    <form
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        void onSave(draft);
      }}
    >
      <label htmlFor={id} className="sr-only">
        Summary
      </label>
      <Textarea
        id={id}
        rows={12}
        value={draft}
        disabled={busy}
        onChange={(e) => {
          setDraft(e.target.value);
        }}
        className="max-w-[68ch] font-mono text-sm"
      />
      <div className="flex gap-2">
        <Button type="submit" variant="primary" size="sm" disabled={busy || draft.trim() === ''}>
          Save
        </Button>
        <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
