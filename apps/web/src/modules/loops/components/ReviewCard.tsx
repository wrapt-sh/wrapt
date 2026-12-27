import { Button, Markdown, Pill, Textarea } from '@wrapt/ui';
import { useState } from 'react';
import { EntityChip } from '@/shell/sdk';
import { fmtWhen, outputKindLabel } from '../format';
import type { Decisions } from '../hooks/useDecisions';
import { mentionedRefs, valueText, type Shown } from '../review-model';
import { ReviewAgain } from './ReviewAgain';

const CHARS = (n: number, limit?: number | null): string =>
  limit ? `${String(n)} / ${String(limit)} characters` : `${String(n)} characters`;

/**
 * A proposal that is not a field change, as the mockup's post card (`.post`, D8): a tag, the
 * targets, the preview, *Approve*, *Edit* (long text only; ADR-0090's decide handler takes edits
 * for field changes and long text, so an outbound post has none) and *Discard*.
 */
export function ReviewCard({
  shown,
  selected,
  editing,
  titles,
  decisions,
  canDecide,
  onSelect,
  onEdit,
  onReject,
  register,
}: {
  shown: Shown;
  selected: boolean;
  editing: boolean;
  titles: ReadonlyMap<string, string>;
  decisions: Decisions;
  canDecide: boolean;
  onSelect: () => void;
  onEdit: (on: boolean) => void;
  onReject: () => void;
  register: (element: HTMLElement | null) => void;
}) {
  const { proposal } = shown;
  const diff = proposal.diff;
  const [text, setText] = useState(diff?.class === 'long_text' ? diff.after_md : '');
  const busy = decisions.busy.has(proposal.key);
  const stale = decisions.stale.get(proposal.key);
  const refs = [
    ...(proposal.target_ref ? [proposal.target_ref] : []),
    ...mentionedRefs(proposal.rationale_md).filter((r) => r !== proposal.target_ref),
  ];

  const tag =
    diff?.class === 'outbound_action'
      ? diff.channel
      : diff?.class === 'entity_create'
        ? `New ${diff.entity_kind}`
        : outputKindLabel(shown.item.kind);
  const note =
    diff?.class === 'outbound_action'
      ? diff.send_at
        ? `Goes out ${fmtWhen(diff.send_at)}`
        : 'Goes out when approved'
      : null;

  let body: React.ReactNode = null;
  let count: string | null = null;
  if (diff?.class === 'outbound_action') {
    body = (
      <div className="max-w-[68ch] text-[13.5px] leading-[1.6] whitespace-pre-wrap">
        {diff.text}
      </div>
    );
    count = CHARS(Array.from(diff.text).length, diff.limit);
  } else if (diff?.class === 'long_text') {
    body = editing ? (
      <Textarea
        aria-label="Edit text"
        rows={6}
        value={text}
        onChange={(event) => {
          setText(event.target.value);
        }}
      />
    ) : (
      <Markdown markdown={diff.after_md} className="max-w-[68ch] text-[13.5px] leading-[1.6]" />
    );
    count = CHARS(Array.from(editing ? text : diff.after_md).length);
  } else if (diff?.class === 'entity_create') {
    body = (
      <dl className="grid grid-cols-[120px_minmax(0,1fr)] gap-x-3 gap-y-1 text-[13px]">
        {diff.fields.map((field) => (
          <div key={field.label} className="contents">
            <dt className="text-fg-3">{field.label}</dt>
            <dd className="break-words whitespace-pre-wrap">{valueText(field.value)}</dd>
          </div>
        ))}
      </dl>
    );
  }

  const approve = (): void => {
    const edits =
      editing && diff?.class === 'long_text' && text !== diff.after_md
        ? { [diff.field]: text }
        : undefined;
    void decisions.approve(shown, edits).then((ok) => {
      if (ok) onEdit(false);
    });
  };

  return (
    <article
      ref={register}
      aria-label={`Proposal ${proposal.key}`}
      data-selected={selected ? 'true' : 'false'}
      tabIndex={-1}
      onFocus={onSelect}
      className="flex flex-col gap-2.5 rounded-lg border border-line bg-surface px-3.5 py-3 shadow-sm outline-none data-[selected=true]:ring-1 data-[selected=true]:ring-line-2"
    >
      <div className="flex flex-wrap items-center gap-2 text-[12.5px]">
        <Pill className="h-5 gap-[5px] rounded-[5px]">{tag}</Pill>
        {note ? <span className="text-fg-3">{note}</span> : null}
        <span className="flex-1" />
        <div className="flex flex-wrap gap-1.5">
          {refs.map((ref) => (
            <EntityChip key={ref} refId={ref} title={titles.get(ref)} />
          ))}
        </div>
      </div>
      {body}
      {canDecide ? (
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" variant="primary" disabled={busy} onClick={approve}>
            {editing ? 'Save and approve' : 'Approve'}
          </Button>
          {diff?.class === 'long_text' && !editing ? (
            <Button
              size="sm"
              disabled={busy}
              onClick={() => {
                onEdit(true);
              }}
            >
              Edit
            </Button>
          ) : null}
          {editing ? (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                onEdit(false);
              }}
            >
              Cancel edit
            </Button>
          ) : null}
          <Button size="sm" variant="ghost" disabled={busy} onClick={onReject}>
            Discard
          </Button>
          {count ? <span className="text-[12px] text-fg-3">{count}</span> : null}
        </div>
      ) : count ? (
        <span className="text-[12px] text-fg-3">{count}</span>
      ) : null}
      {stale ? (
        <ReviewAgain
          proposal={proposal}
          state={stale}
          busy={busy}
          canDecide={canDecide}
          onApprove={() => void decisions.approveAgain(shown)}
          onReject={onReject}
        />
      ) : null}
    </article>
  );
}
