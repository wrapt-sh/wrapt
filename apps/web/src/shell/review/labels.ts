import type { Paths } from '@wrapt/api-client/client';

type Proposal =
  Paths['/api/v1/review/proposals/{key}']['get']['responses'][200]['content']['application/json'];
type ProposalClass = Proposal['class'];
type ProposalState = Proposal['state'];
type RejectReason = NonNullable<NonNullable<Proposal['decision']>['reason_code']>;

export const stateLabels: Record<ProposalState, string> = {
  pending: 'Pending',
  approved: 'Approved',
  applied: 'Applied',
  failed: 'Could not apply',
  rejected: 'Rejected',
  expired: 'Expired',
  withdrawn: 'Withdrawn',
  auto_applied: 'Applied automatically',
  reverted: 'Reverted',
};
export const classLabels: Record<ProposalClass, string> = {
  entity_patch: 'Field change',
  entity_create: 'New entity',
  long_text: 'Text change',
  outbound_action: 'Outbound action',
};
export const rejectReasonLabels: Record<RejectReason, string> = {
  wrong: 'Wrong',
  low_quality: 'Low quality',
  not_needed: 'Not needed',
  duplicate: 'Duplicate',
  other: 'Other',
};
export const outcomeLabels = {
  applying: 'Applying…',
  retrying: 'Retrying…',
  reverting: 'Reverting…',
  applied: 'Applied',
  auto_applied: 'Applied automatically',
  failed: 'Could not apply',
  rejected: 'Rejected',
  reverted: 'Reverted',
  expired: 'Expired',
  withdrawn: 'Withdrawn',
  pending: 'Waiting for review',
  policy: 'Being applied automatically',
} as const;
export type ProposalOutcome = keyof typeof outcomeLabels;
