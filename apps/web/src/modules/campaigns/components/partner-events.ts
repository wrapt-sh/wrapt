import { PARTNER_STAGE_LABEL, type PartnerEvent } from '../types';

const KIND_TEXT: Readonly<Record<PartnerEvent['kind'], string>> = {
  created: 'Added the partner',
  stage: 'Moved the partner',
  access: 'Recorded access',
  deliverable: 'Changed the deliverables',
  reach: 'Changed the reach',
  link: 'Created the tracked link',
  feedback: 'Added feedback',
  updated: 'Updated the partner',
  merged: 'Merged a duplicate person',
  mail_sent: 'Mail sent',
};

/**
 * One history line: "Moved from Contacted to Replied", then the note or detail when there is one.
 * A sent mail reads "Mail sent to <partner>: <subject>" (the detail is the subject).
 */
export function eventText(event: PartnerEvent, partnerName?: string): string {
  let text = KIND_TEXT[event.kind];
  if (event.kind === 'mail_sent' && partnerName !== undefined) text = `Mail sent to ${partnerName}`;
  if (event.kind === 'stage' && event.to_stage !== null) {
    text =
      event.from_stage === null
        ? `Moved to ${PARTNER_STAGE_LABEL[event.to_stage]}`
        : `Moved from ${PARTNER_STAGE_LABEL[event.from_stage]} to ${PARTNER_STAGE_LABEL[event.to_stage]}`;
  }
  return event.detail === '' ? text : `${text}: ${event.detail}`;
}
