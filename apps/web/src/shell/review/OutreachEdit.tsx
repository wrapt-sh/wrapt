import { Input, Textarea } from '@wrapt/ui';
import { useId } from 'react';
import { isEmailAddress, MAX_BODY_BYTES, MAX_RECIPIENTS, MAX_SUBJECT } from '../mail/validate';
import type { DiffDoc } from './api';
import { parseRecipient } from './OutreachCard';

/** What the edit of an email proposal holds while the reviewer types. */
export interface OutreachDraft {
  to: string;
  cc: string;
  subject: string;
  text: string;
}

const list = (value: string): string[] =>
  value
    .split(/[,;\n]+/)
    .map((v) => v.trim())
    .filter(Boolean);
const same = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && a.every((v, i) => v === b[i]);

function outbound(diff: DiffDoc | null | undefined) {
  return diff?.class === 'outbound_action' ? diff : undefined;
}

export function outreachInitial(diff: DiffDoc | null | undefined): OutreachDraft {
  const d = outbound(diff);
  return {
    to: (d?.recipients ?? []).join(', '),
    cc: (d?.cc ?? []).join(', '),
    subject: d?.subject ?? '',
    text: d?.text ?? '',
  };
}

/**
 * The fields the reviewer changed, as the `edits` of the approval (the proposal's own field names),
 * and the first thing wrong with the draft ('' when it can be sent). The rules are the compose
 * dialog's: valid addresses, at most 20 recipients, a one-line subject, at most 100 KB of text.
 */
export function outreachEdits(
  diff: DiffDoc | null | undefined,
  draft: OutreachDraft,
): { edits: Record<string, unknown>; error: string } {
  const d = outbound(diff);
  const to = list(draft.to),
    cc = list(draft.cc),
    subject = draft.subject.trim();
  let error = '';
  const bad = [...to, ...cc].find((v) => !isEmailAddress(parseRecipient(v).email));
  if (to.length === 0) error = 'Add at least one recipient';
  else if (bad !== undefined) error = `${bad} is not a valid email address`;
  else if (to.length + cc.length > MAX_RECIPIENTS)
    error = `At most ${String(MAX_RECIPIENTS)} recipients in To and Cc together`;
  else if (subject === '') error = 'A subject is required';
  else if (subject.length > MAX_SUBJECT || /[\r\n]/.test(draft.subject))
    error = `The subject is one line of at most ${String(MAX_SUBJECT)} characters`;
  else if (new TextEncoder().encode(draft.text).length > MAX_BODY_BYTES)
    error = 'The text is too long (at most 100 KB)';
  const edits: Record<string, unknown> = {};
  if (!same(to, d?.recipients ?? [])) edits.to = to;
  if (!same(cc, d?.cc ?? [])) edits.cc = cc;
  if (subject !== (d?.subject ?? '')) edits.subject = subject;
  if (draft.text !== (d?.text ?? '')) edits.text = draft.text;
  return { edits, error };
}

export function OutreachEditFields({
  value,
  onChange,
  disabled,
  error,
}: {
  value: OutreachDraft;
  onChange: (value: OutreachDraft) => void;
  disabled: boolean;
  error: string;
}) {
  const id = useId();
  const row = (key: 'to' | 'cc' | 'subject', label: string) => (
    <div className="space-y-1">
      <label htmlFor={`${id}-${key}`} className="text-sm font-medium">
        {label}
      </label>
      <Input
        id={`${id}-${key}`}
        value={value[key]}
        disabled={disabled}
        onChange={(event) => {
          onChange({ ...value, [key]: event.target.value });
        }}
      />
    </div>
  );
  return (
    <>
      {row('to', 'To')}
      {row('cc', 'Cc')}
      {row('subject', 'Subject')}
      <div className="space-y-1">
        <label htmlFor={`${id}-text`} className="text-sm font-medium">
          Message
        </label>
        <Textarea
          id={`${id}-text`}
          rows={10}
          value={value.text}
          disabled={disabled}
          onChange={(event) => {
            onChange({ ...value, text: event.target.value });
          }}
          className="font-mono"
        />
      </div>
      {error && (
        <p role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      )}
    </>
  );
}
