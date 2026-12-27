import { Button, Textarea } from '@wrapt/ui';
import { useEffect, useId, useRef, useState } from 'react';
import type { LoopWrites } from '../hooks/useLoopWrites';

/**
 * The Instructions section (D7a). Editable for the owner and admins: on blur with a change it
 * saves a draft with the full definition. A 412 (the text changed under the person) keeps their
 * text, shows the server's beside it and offers *Keep mine* (save again on the new version, a new
 * `Idempotency-Key`) or *Use theirs* (ADR-0021). When a draft exists on a published loop
 * the header says "Unpublished changes · Publish vN".
 */
export function InstructionsSection({
  server,
  editable,
  unpublished,
  publishLabel,
  writes,
  onPublish,
}: {
  /** The instructions the server holds: the draft's, else the current version's. */
  server: string;
  editable: boolean;
  /** The loop is published and has a draft. */
  unpublished: boolean;
  publishLabel: string;
  writes: LoopWrites;
  onPublish: () => void;
}) {
  const id = useId();
  const [text, setText] = useState(server);
  /** What the textarea was last in step with; a different server text is a change by someone else. */
  const known = useRef(server);
  /** The version and text the person's edit started from (ADR-0021); null when no edit is open. */
  const editStart = useRef<{ version: number; text: string } | null>(null);
  const [theirs, setTheirs] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);

  // A change from the server while nothing is being typed refreshes the box; a typed edit stays.
  useEffect(() => {
    if (server === known.current) return;
    setText((now) => (now === known.current ? server : now));
    known.current = server;
  }, [server]);

  const save = async (value: string, rebase = false): Promise<void> => {
    setSaving(true);
    setSaved(false);
    const start = rebase ? null : editStart.current;
    let result = await writes.saveInstructions(value, start?.version);
    // The loop moved on for another reason and the text is as the edit began: save again on its version.
    if (result.status === 'conflict' && start !== null && result.theirs === start.text) {
      result = await writes.saveInstructions(value);
    }
    setSaving(false);
    if (result.status === 'saved') {
      known.current = value;
      editStart.current = null;
      setTheirs(null);
      setSaved(true);
    } else if (result.status === 'conflict') {
      setTheirs(result.theirs);
    }
  };

  return (
    <div className="flex flex-col gap-2.5">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-md font-semibold">
          <label htmlFor={id}>Instructions</label>
        </h3>
        <span className="text-sm text-fg-3">What the agent is told on every run</span>
        <span className="flex-1" />
        {unpublished && (
          <>
            <span className="text-sm text-fg-2">Unpublished changes ·</span>
            <Button size="sm" variant="primary" onClick={onPublish}>
              {publishLabel}
            </Button>
          </>
        )}
      </div>
      <Textarea
        id={id}
        rows={4}
        value={text}
        readOnly={!editable}
        onChange={(event) => {
          editStart.current ??= { version: writes.currentVersion(), text: known.current };
          setText(event.target.value);
          setSaved(false);
        }}
        onBlur={() => {
          if (text === known.current) editStart.current = null;
          else if (editable && theirs === null) void save(text);
        }}
      />
      <div aria-live="polite" className={saving || saved ? 'text-sm text-fg-3' : 'sr-only'}>
        {saving ? 'Saving…' : saved ? 'Saved to the draft' : ''}
      </div>
      {theirs !== null && (
        <div
          role="alert"
          className="flex flex-col gap-2 rounded-[7px] border border-warn px-3 py-2.5 text-[12.5px]"
        >
          <b className="font-medium">These instructions changed while you were editing.</b>
          <span className="text-fg-2">Theirs:</span>
          <pre className="max-h-40 overflow-y-auto rounded-sm bg-sunken px-2.5 py-2 font-sans text-md whitespace-pre-wrap">
            {theirs}
          </pre>
          <div className="flex gap-2">
            <Button
              size="sm"
              variant="primary"
              disabled={saving}
              onClick={() => {
                void save(text, true);
              }}
            >
              Keep mine
            </Button>
            <Button
              size="sm"
              disabled={saving}
              onClick={() => {
                known.current = theirs;
                editStart.current = null;
                setText(theirs);
                setTheirs(null);
              }}
            >
              Use theirs
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
