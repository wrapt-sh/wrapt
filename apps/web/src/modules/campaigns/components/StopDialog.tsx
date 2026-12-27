import { toApiError } from '@wrapt/api-client/query';
import { SegmentedControl, Textarea } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { isProposed, lifecycleAction, tasksQuery } from '../api';
import { STOP_REASON_OPTIONS } from '../model';
import type { Campaign, Proposed, StopBody, StopReason } from '../types';
import { actionErrorText } from './action-error';
import { LifecycleDialog } from './LifecycleDialog';
import { Field } from './NewCampaignDialog';
import { SELECT_CLASS } from './ListControls';

const FINISHED = ['done', 'canceled', 'cancelled'];

const KEEP_OR_CANCEL = [
  { value: 'keep', label: 'Keep them open' },
  { value: 'cancel', label: 'Cancel them' },
] as const;

/**
 * The Stop dialog (mockup `MODALS.cpStop`): a required reason, details, what stopping does, and
 * whether the open tasks stay open or are cancelled. The body is `{ reason, note?, open_tasks }`.
 * Spend is not stopped for you; the explanation says so.
 */
export function StopDialog({
  campaign,
  open,
  onOpenChange,
  onProposed,
}: {
  campaign: Campaign;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onProposed: (proposal: Proposed) => void;
}) {
  const id = useId();
  const [reason, setReason] = useState<StopReason | ''>('');
  const [note, setNote] = useState('');
  const [openTasks, setOpenTasks] = useState<'keep' | 'cancel'>('keep');
  const [error, setError] = useState<string>();
  const tasks = useQuery({ ...tasksQuery(campaign.key), enabled: open });
  const count = (tasks.data ?? []).filter((t) => !FINISHED.includes(t.status)).length;

  const close = (next: boolean): void => {
    if (!next) {
      setReason('');
      setNote('');
      setOpenTasks('keep');
      setError(undefined);
    }
    onOpenChange(next);
  };

  const stop = useMutation({
    mutationFn: (body: StopBody) => lifecycleAction(campaign.key, 'stop', body, campaign.version),
    onSuccess: (result) => {
      if (isProposed(result)) onProposed(result);
      else notify({ title: `${campaign.key} stopped. Results keep arriving` });
      close(false);
    },
    onError: (e) => {
      if (toApiError(e).status === 403) notify({ title: actionErrorText(e) });
      setError(actionErrorText(e));
    },
  });

  const submit = (): void => {
    setError(undefined);
    if (reason === '') {
      setError('Choose a reason to stop the campaign.');
      return;
    }
    stop.mutate({
      reason,
      open_tasks: openTasks,
      ...(note.trim() === '' ? {} : { note: note.trim() }),
    });
  };

  return (
    <LifecycleDialog
      open={open}
      onOpenChange={close}
      title={`Stop ${campaign.key}?`}
      subtitle={campaign.name}
      submitLabel="Stop campaign"
      danger
      pending={stop.isPending}
      error={error}
      onSubmit={submit}
    >
      <Field label="Reason (required)" id={`${id}-reason`}>
        <select
          id={`${id}-reason`}
          className={SELECT_CLASS}
          value={reason}
          aria-invalid={error !== undefined && reason === '' ? true : undefined}
          onChange={(event) => {
            setReason(event.target.value as StopReason | '');
          }}
        >
          <option value="">Choose a reason…</option>
          {STOP_REASON_OPTIONS.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </Field>
      <Field label="Details" id={`${id}-note`}>
        <Textarea
          id={`${id}-note`}
          rows={2}
          value={note}
          placeholder="For example: CPL 4x target after 3 weeks"
          onChange={(event) => {
            setNote(event.target.value);
          }}
        />
      </Field>
      <p className="max-w-[68ch] text-[12.5px] leading-[1.6] text-fg-2">
        Stopping adds the Stop + 30 and Stop + 90 day readout windows; closing needs every window
        taken or waived with a reason. Results keep arriving: tracked links stay live and leads keep
        being attributed. The status goes to Stopped now and to Measuring after the next readout.
        Spend is not stopped for you; pause the ads in their own tool.
      </p>
      <div className="flex flex-col gap-[5px]">
        <span id={`${id}-tasks`} className="text-sm font-medium text-fg-2">
          {count} open {count === 1 ? 'task' : 'tasks'}
        </span>
        <SegmentedControl
          label="Open tasks"
          options={KEEP_OR_CANCEL}
          value={openTasks}
          onValueChange={setOpenTasks}
        />
      </div>
    </LifecycleDialog>
  );
}
