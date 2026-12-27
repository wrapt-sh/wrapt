import type { InboxClass } from '@/shell/inbox/api';

export type NotificationChannel = 'email_immediate' | 'email_digest';
interface NotificationLink {
  type?: string;
  channel?: NotificationChannel;
}

/** Email links are read only by the lazy Notifications section; bad values are dropped. */
export function validateNotificationLink(search: Record<string, unknown>): NotificationLink {
  const result: NotificationLink = {};
  if (
    typeof search.type === 'string' &&
    search.type.length <= 100 &&
    /^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$/.test(search.type)
  )
    result.type = search.type;
  if (search.channel === 'email_immediate' || search.channel === 'email_digest')
    result.channel = search.channel;
  return result;
}

/** ADR-0090's type labels plus the types used by the mock Inbox. Modules own registration. */
export const notificationTypes: Readonly<Record<string, { label: string; class?: InboxClass }>> = {
  'review.request': { label: 'Review request', class: 'review_request' },
  'review.apply_failed': { label: 'Review application failed', class: 'alert' },
  'comments.mention': { label: 'Comment mention', class: 'mention' },
  'comments.reply': { label: 'Comment reply', class: 'mention' },
  'identity.grant_requested': { label: 'Access grant requested', class: 'decision_due' },
  'tasks.assigned': { label: 'Task assigned', class: 'assignment' },
  'tasks.suggested': { label: 'Task suggested', class: 'action_item' },
  'tasks.overdue': { label: 'Task overdue', class: 'alert' },
  'tasks.pr_closed_unmerged': { label: 'PR closed without merging', class: 'action_item' },
  'meetings.recording_failed': { label: 'Meeting recording failed', class: 'alert' },
  'meetings.connect_calendar': { label: 'Connect your Google Calendar', class: 'action_item' },
  'meetings.zoom_connect_needed': { label: 'Zoom connection needed', class: 'action_item' },
  'meetings.objection_quarantine': { label: 'Meeting objection quarantine', class: 'decision_due' },
  'meetings.no_teammate_alert': { label: 'Meeting has no teammate', class: 'alert' },
  'threads.waiting_for_reply': { label: 'Thread waiting for a reply', class: 'alert' },
  'threads.approval_requested': { label: 'Thread approval requested' },
  'threads.failed': { label: 'Thread failed' },
  'threads.handover_requested': { label: 'Thread handover requested' },
  'threads.budget_warning': { label: 'Thread budget warning' },
  'threads.ttl_warning': { label: 'Thread time limit warning' },
  'threads.bucket_unhealthy': { label: 'Thread account pool unhealthy' },
  'loops.run_failed': { label: 'Loop run failed', class: 'alert' },
  'loops.auto_paused': { label: 'Loop automatically paused', class: 'alert' },
  'loops.budget_warning': { label: 'Loop budget warning', class: 'alert' },
  'loops.permission_revoked': { label: 'Loop permission revoked', class: 'alert' },
  'ab.decision_due': { label: 'A/B test decision due', class: 'decision_due' },
  'crm.deal_assigned': { label: 'Deal assigned', class: 'assignment' },
  'crm.no_next_action': { label: 'Deal has no next action', class: 'decision_due' },
  'crm.company_suggested': { label: 'Company suggested', class: 'action_item' },
  'crm.signal': { label: 'CRM signal', class: 'alert' },
  'web.tracking_anomaly': { label: 'Tracking anomaly', class: 'alert' },
  'product.tracking_degraded': { label: 'Tracking degraded', class: 'alert' },
  'revenue.sync_failed': { label: 'Revenue sync failed', class: 'alert' },
  'revenue.checks_failed': { label: 'Revenue checks failed', class: 'alert' },
  'revenue.reconciliation_drift': { label: 'Revenue reconciliation drift', class: 'alert' },
  'revenue.unmapped_digest': { label: 'Unmapped revenue digest', class: 'alert' },
  'metering.budget_threshold': { label: 'Budget threshold reached', class: 'alert' },
  'meetings.action': { label: 'Meeting action item', class: 'action_item' },
};
