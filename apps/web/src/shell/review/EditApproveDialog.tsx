import { Button, DialogBody, DialogFooter, Input, ProseDiff, Textarea } from '@wrapt/ui';
import { useEffect, useId, useState, type ReactNode } from 'react';
import { clearReviewEdit, peekReviewEdit, saveReviewEdit } from '../mail/draftStore';
import { ReconnectEmailButton } from '../mail/ReconnectEmailButton';
import { useEmailState } from '../mail/useEmailState';
import { ProposalMarkdown } from './ProposalMarkdown';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import type { ApproveBody, Proposal } from './api';
import { DecisionDialog, DecisionValidation, NoteField } from './DecisionDialog';
import { valueText } from './DiffView';
import { isOutreach } from './model';
import {
  OutreachEditFields,
  outreachEdits,
  outreachInitial,
  type OutreachDraft,
} from './OutreachEdit';

export const editableTypes = new Set(['text', 'enum', 'number', 'date']);
/** The fields an email proposal's edit may change (ADR-0110: `to`, `cc`, `subject`, `text`). */
export const OUTREACH_FIELDS = ['to', 'cc', 'subject', 'text'];
export function readableFields(p: Proposal): string[] {
  if (isOutreach(p)) return OUTREACH_FIELDS;
  return p.diff?.class === 'entity_patch'
    ? p.diff.rows.map((r) => r.field)
    : p.diff?.class === 'long_text'
      ? [p.diff.field]
      : [];
}
export function editableFields(p: Proposal): string[] {
  if (isOutreach(p)) return OUTREACH_FIELDS;
  return p.diff?.class === 'entity_patch'
    ? p.diff.rows.filter((r) => editableTypes.has(r.value_type)).map((r) => r.field)
    : p.diff?.class === 'long_text'
      ? [p.diff.field]
      : [];
}
/**
 * The submit of an email edit: Send from my Gmail, or, when email is not enabled, Reconnect Google
 * right here. The reconnect keeps what was typed (`onKeep`) so it is still in the editor after OAuth.
 */
function OutreachSubmit({
  forcedOff,
  blocked,
  pending,
  invalid,
  onKeep,
}: {
  forcedOff: boolean;
  blocked: boolean;
  pending: boolean;
  invalid: boolean;
  onKeep: () => void;
}) {
  const email = useEmailState();
  const off = forcedOff || (!email.isLoading && email.state !== 'enabled');
  return off ? (
    <ReconnectEmailButton disabled={blocked || pending} onBeforeRedirect={onKeep} />
  ) : (
    <Button type="submit" variant="primary" disabled={blocked || pending || invalid}>
      Send from my Gmail
    </Button>
  );
}

const NO_EMAIL: OutreachDraft = { to: '', cc: '', subject: '', text: '' };

function inputValue(value: unknown) {
  return value == null ? '' : valueText(value);
}

export function EditApproveDialog({
  opened,
  displayedVersion,
  expectedVersion,
  pending,
  error,
  mailOff = false,
  recovery,
  onClose,
  onSubmit,
}: {
  opened: Proposal;
  displayedVersion: number;
  expectedVersion: number | undefined;
  pending: boolean;
  error: string | undefined;
  /** The server said the Google connection cannot send: the editor offers Reconnect. */
  mailOff?: boolean;
  recovery: ReactNode;
  onClose: () => void;
  onSubmit: (body: ApproveBody) => void;
}) {
  const id = useId();
  const diff = opened.diff;
  const [values, setValues] = useState<Record<string, string>>(() =>
    diff?.class === 'entity_patch'
      ? Object.fromEntries(
          diff.rows
            .filter((r) => editableTypes.has(r.value_type))
            .map((r) => [r.field, inputValue(r.after)]),
        )
      : {},
  );
  const [markdown, setMarkdown] = useState(diff?.class === 'long_text' ? diff.after_md : '');
  const [preview, setPreview] = useState(markdown);
  const outreach = !__WRAPT_CORE__ && isOutreach(opened);
  // An edit kept before the Google redirect, made on this version of the proposal, comes back.
  const [kept] = useState(() => {
    const edit = outreach ? peekReviewEdit(opened.key) : undefined;
    return edit?.version === opened.version ? edit : undefined;
  });
  useEffect(() => {
    if (outreach) clearReviewEdit(opened.key);
  }, [outreach, opened.key]);
  const [mail, setMail] = useState<OutreachDraft>(
    () => kept?.mail ?? (outreach ? outreachInitial(diff) : NO_EMAIL),
  );
  const [note, setNote] = useState(kept?.note ?? '');
  useEffect(() => {
    const timer = setTimeout(() => {
      setPreview(markdown);
    }, 300);
    return () => {
      clearTimeout(timer);
    };
  }, [markdown]);
  const edits: Record<string, unknown> = {};
  const errors: Record<string, string> = {};
  if (diff?.class === 'entity_patch')
    for (const row of diff.rows) {
      const value = values[row.field];
      if (value === undefined || value === inputValue(row.after)) continue;
      if (row.value_type === 'number') {
        if (!value.trim() || !Number.isFinite(Number(value)))
          errors[row.field] = `Enter a valid number for ${row.label}`;
        else if (Number(value) !== row.after) edits[row.field] = Number(value);
      } else edits[row.field] = value;
    }
  if (diff?.class === 'long_text' && markdown !== diff.after_md) edits[diff.field] = markdown;
  const mailChange = outreach ? outreachEdits(diff, mail) : { edits: {}, error: '' };
  Object.assign(edits, mailChange.edits);
  const disabled = pending || !!recovery;
  const invalid =
    Object.keys(errors).length > 0 || Array.from(note).length > 2000 || mailChange.error !== '';
  return (
    <DecisionDialog
      title={outreach ? 'Edit email' : 'Edit & approve'}
      description={
        outreach
          ? 'Change the email, then send it from your Gmail.'
          : 'Review your changes before applying this proposal.'
      }
      onClose={onClose}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (!invalid && !disabled)
            onSubmit({
              ...(Object.keys(edits).length ? { edits } : {}),
              ...(note ? { note } : {}),
            });
        }}
      >
        <DialogBody>
          {displayedVersion !== opened.version && displayedVersion !== expectedVersion && (
            <p role="status" className="rounded-md border border-line-2 bg-sunken p-3 text-sm">
              This proposal changed since you opened it
            </p>
          )}
          {diff?.class === 'entity_patch' &&
            diff.rows.map((row, index) => (
              <div key={row.field} className="space-y-1">
                {editableTypes.has(row.value_type) ? (
                  <>
                    <label htmlFor={`${id}-${String(index)}`} className="text-sm font-medium">
                      {row.label}
                    </label>
                    <Input
                      id={`${id}-${String(index)}`}
                      type={row.value_type === 'date' ? 'date' : 'text'}
                      inputMode={row.value_type === 'number' ? 'decimal' : undefined}
                      disabled={disabled}
                      value={values[row.field] ?? ''}
                      aria-invalid={!!errors[row.field]}
                      aria-describedby={
                        errors[row.field] ? `${id}-${String(index)}-error` : undefined
                      }
                      onChange={(event) => {
                        setValues((previous) => ({ ...previous, [row.field]: event.target.value }));
                      }}
                    />
                    {errors[row.field] && (
                      <p
                        id={`${id}-${String(index)}-error`}
                        role="alert"
                        className="text-sm text-bad-ink"
                      >
                        {errors[row.field]}
                      </p>
                    )}
                  </>
                ) : (
                  <>
                    <p className="text-sm font-medium">{row.label} (read-only)</p>
                    <p className="text-sm whitespace-pre-wrap break-words text-fg-2">
                      {valueText(row.after)}
                    </p>
                  </>
                )}
              </div>
            ))}
          {outreach && (
            <OutreachEditFields
              value={mail}
              onChange={setMail}
              disabled={disabled}
              error={mailChange.error}
            />
          )}
          {diff?.class === 'long_text' && (
            <>
              <label htmlFor={`${id}-markdown`} className="text-sm font-medium">
                Markdown
              </label>
              <Textarea
                id={`${id}-markdown`}
                rows={10}
                value={markdown}
                disabled={disabled}
                onChange={(event) => {
                  setMarkdown(event.target.value);
                }}
                className="font-mono"
              />
              <ProseDiff
                label="Edit preview"
                before={diff.before_md}
                after={preview}
                renderPreview={(text) => <ProposalMarkdown markdown={text} />}
              />
            </>
          )}
          <NoteField value={note} onChange={setNote} disabled={disabled} />
          <DecisionValidation message={error} />
          {recovery}
          <WriteNote />
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          {!recovery && (
            <WriteGate>
              {(blocked) =>
                outreach ? (
                  <OutreachSubmit
                    forcedOff={mailOff}
                    blocked={blocked}
                    pending={pending}
                    invalid={invalid}
                    onKeep={() => {
                      saveReviewEdit(opened.key, { version: opened.version, mail, note });
                    }}
                  />
                ) : (
                  <Button type="submit" variant="primary" disabled={blocked || pending || invalid}>
                    Edit & approve
                  </Button>
                )
              }
            </WriteGate>
          )}
        </DialogFooter>
      </form>
    </DecisionDialog>
  );
}
