import type { InboxClass, InboxTab, Severity } from './api';
export const classLabels: Record<InboxClass, string> = {
  assignment: 'Assignments',
  mention: 'Mentions',
  review_request: 'Review requests',
  action_item: 'Action items',
  decision_due: 'Decisions due',
  alert: 'Alerts',
};
export const severityLabels: Record<Severity, string> = {
  bad: 'Urgent',
  warn: 'Warning',
  info: 'Info',
};
export const tabLabels: Record<InboxTab, string> = {
  all: 'All',
  needs_action: 'Needs action',
  mentions: 'Mentions',
  review: 'Review',
  done: 'Done',
  snoozed: 'Snoozed',
};
export const emptyStates: Record<InboxTab, string> = {
  all: 'You’re all caught up',
  needs_action: 'Nothing needs you',
  mentions: 'No mentions or assignments',
  review: 'Nothing to review',
  done: 'No completed items yet',
  snoozed: 'Nothing snoozed',
};
