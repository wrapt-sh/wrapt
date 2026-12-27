import { Input } from '@wrapt/ui';
import { toApiError } from '@wrapt/api-client/query';
import { useEffect, useRef, useState } from 'react';
import { notify } from '@/shell/sdk';
import { renameStage } from '../api';

export interface StageRenameProps {
  /** The stage key (`demo`). */
  stage: string;
  /** The stage's name as the pipeline holds it. */
  name: string;
  disabled?: boolean;
}

/**
 * The column name; double-click (or Enter or F2 on it) renames the stage, as in acme-crm
 * (CRM-FR-01). Enter or leaving the field saves, Esc cancels. The new name shows at once and
 * the pipeline and board refetch when the write ends.
 */
export function StageRename({ stage, name, disabled = false }: StageRenameProps) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(name);
  const [saving, setSaving] = useState<string | undefined>();
  const finished = useRef(false);
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (editing) field.current?.focus();
  }, [editing]);

  const begin = () => {
    if (disabled) return;
    finished.current = false;
    setDraft(name);
    setEditing(true);
  };
  const finish = (save: boolean) => {
    if (finished.current) return;
    finished.current = true;
    setEditing(false);
    const next = draft.trim();
    if (!save || next === '' || next === name) return;
    setSaving(next);
    renameStage(stage, next)
      .catch((error: unknown) => {
        notify({
          title: 'Could not rename the stage',
          description: toApiError(error).message,
        });
      })
      .finally(() => {
        setSaving(undefined);
      });
  };

  if (editing)
    return (
      <Input
        aria-label="Stage name"
        ref={field}
        value={draft}
        maxLength={40}
        className="h-6 w-28 min-w-0 px-1.5 text-base font-medium"
        onChange={(event) => {
          setDraft(event.target.value);
        }}
        onFocus={(event) => {
          event.currentTarget.select();
        }}
        onBlur={() => {
          finish(true);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') {
            event.preventDefault();
            finish(true);
          } else if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            finish(false);
          }
        }}
      />
    );
  return (
    <button
      type="button"
      data-stage={stage}
      title={disabled ? undefined : 'Double-click to rename'}
      className="cursor-default rounded-[5px] text-left outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
      onDoubleClick={begin}
      onKeyDown={(event) => {
        if (event.key === 'F2' || (event.key === 'Enter' && !event.repeat)) {
          event.preventDefault();
          begin();
        }
      }}
    >
      {saving ?? name}
    </button>
  );
}
