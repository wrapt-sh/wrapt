import { Button, Icon } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { deletePartner, movePartner } from '../api';
import { canRecordAccess } from '../partners-model';
import {
  PARTNER_STAGES,
  PARTNER_STAGE_LABEL,
  type Campaign,
  type Partner,
  type PartnerStage,
} from '../types';
import { CreatePartnerLinkDialog } from './CreatePartnerLinkDialog';
import { EditPartnerDialog } from './EditPartnerDialog';
import { SELECT_CLASS } from './ListControls';
import { reportFailure } from './partner-failure';
import { RecordAccessDialog } from './RecordAccessDialog';

type Dialog = 'access' | 'edit' | 'link' | undefined;

/**
 * The partner's actions (only for someone who may edit an open campaign): record trial access
 * (contacted and replied; the mockup's "Grant trial access"), move the stage, edit deliverables
 * and reach, create the tracked link, delete. `onProblem` shows a refusal in the panel.
 */
export function PartnerActions({
  campaign,
  partner,
  onProblem,
  onDeleted,
}: {
  campaign: Campaign;
  partner: Partner;
  onProblem: (text: string | undefined) => void;
  onDeleted: () => void;
}) {
  const [dialog, setDialog] = useState<Dialog>();
  const [confirming, setConfirming] = useState(false);
  const move = useMutation({
    mutationFn: (stage: PartnerStage) =>
      movePartner(campaign.key, partner.id, { stage }, partner.version),
    onError: (error) => {
      reportFailure(error, onProblem);
    },
  });
  const remove = useMutation({
    mutationFn: () => deletePartner(campaign.key, partner.id),
    onSuccess: onDeleted,
    onError: (error) => {
      setConfirming(false);
      reportFailure(error, onProblem);
    },
  });
  const close = (open: boolean): void => {
    if (!open) setDialog(undefined);
  };
  const waiting = partner.access_proposal !== null;
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {partner.stage === 'contacted' || partner.stage === 'replied' ? (
        <Button
          size="sm"
          variant="primary"
          disabled={waiting}
          onClick={() => {
            onProblem(undefined);
            setDialog('access');
          }}
        >
          {waiting ? 'Waiting for review' : 'Record trial access'}
        </Button>
      ) : null}
      <select
        aria-label="Move stage"
        className={`${SELECT_CLASS} h-7 text-sm`}
        value={partner.stage}
        disabled={move.isPending}
        onChange={(event) => {
          onProblem(undefined);
          move.mutate(event.target.value as PartnerStage);
        }}
      >
        {PARTNER_STAGES.map((s) => (
          <option key={s} value={s}>
            {PARTNER_STAGE_LABEL[s]}
          </option>
        ))}
      </select>
      <Button
        size="sm"
        onClick={() => {
          onProblem(undefined);
          setDialog('edit');
        }}
      >
        Edit deliverables and reach
      </Button>
      {partner.link === null ? (
        <Button
          size="sm"
          onClick={() => {
            onProblem(undefined);
            setDialog('link');
          }}
        >
          <Icon icon={Plus} size={14} />
          Create tracked link
        </Button>
      ) : null}
      {confirming ? (
        <span className="inline-flex items-center gap-1.5">
          <span className="text-fg-2">Delete this partner?</span>
          <Button
            size="sm"
            disabled={remove.isPending}
            onClick={() => {
              onProblem(undefined);
              remove.mutate();
            }}
          >
            Delete
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              setConfirming(false);
            }}
          >
            Keep
          </Button>
        </span>
      ) : (
        <Button
          size="sm"
          variant="ghost"
          onClick={() => {
            setConfirming(true);
          }}
        >
          Delete partner
        </Button>
      )}
      {dialog === 'access' && canRecordAccess(partner.stage) ? (
        <RecordAccessDialog campaign={campaign} partner={partner} open onOpenChange={close} />
      ) : null}
      {dialog === 'edit' ? (
        <EditPartnerDialog campaign={campaign} partner={partner} open onOpenChange={close} />
      ) : null}
      {dialog === 'link' ? (
        <CreatePartnerLinkDialog campaign={campaign} partner={partner} open onOpenChange={close} />
      ) : null}
    </div>
  );
}
