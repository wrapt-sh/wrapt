import { Button, Textarea } from '@wrapt/ui';
import { useId, useState } from 'react';
import type { DescriptionConflict as Conflict } from '../types';

export function DescriptionConflict({
  conflict,
  disabled,
  onSave,
  onTakeTheirs,
}: {
  conflict: Conflict;
  disabled: boolean;
  onSave: (markdown: string) => void;
  onTakeTheirs: () => void;
}) {
  const [merged, setMerged] = useState(conflict.merged_with_markers ?? '');
  const id = useId();
  return (
    <section
      aria-label="Description conflict"
      className="space-y-4 rounded-md border border-warn-ink p-4"
    >
      <h3 className="text-lg font-semibold">Resolve description changes</h3>
      <p className="text-sm text-fg-2">
        You and someone else edited the same part. Choose a version or resolve the merged text.
      </p>
      <div className="grid gap-3 sm:grid-cols-2">
        <div>
          <h4 className="mb-2 text-sm font-medium">Theirs</h4>
          <pre
            aria-label="Their description"
            className="rounded-md bg-sunken p-3 text-sm whitespace-pre-wrap break-words"
          >
            {conflict.theirs}
          </pre>
        </div>
        <div>
          <h4 className="mb-2 text-sm font-medium">Yours</h4>
          <pre
            aria-label="Your description"
            className="rounded-md bg-sunken p-3 text-sm whitespace-pre-wrap break-words"
          >
            {conflict.mine}
          </pre>
        </div>
      </div>
      <div className="flex gap-2">
        <Button
          disabled={disabled}
          onClick={() => {
            onSave(conflict.mine);
          }}
        >
          Keep mine
        </Button>
        <Button disabled={disabled} onClick={onTakeTheirs}>
          Take theirs
        </Button>
      </div>
      {conflict.merged_with_markers !== undefined && (
        <div className="space-y-2">
          <label className="text-sm font-medium" htmlFor={id}>
            Merged description
          </label>
          <Textarea
            id={id}
            rows={8}
            value={merged}
            disabled={disabled}
            onChange={(e) => {
              setMerged(e.target.value);
            }}
          />
          <Button
            variant="primary"
            disabled={disabled}
            onClick={() => {
              onSave(merged);
            }}
          >
            Save merged description
          </Button>
        </div>
      )}
    </section>
  );
}
