import { describe, expect, it } from 'vitest';
import { notificationTypes, validateNotificationLink } from './notification-link';

describe('notification link search @SHL-FR-71', () => {
  it.each(['comments.mention', 'a.b_c2.d3', `a.${'b'.repeat(98)}`])(
    'accepts a type id up to 100 characters (%s)',
    (type) => {
      expect(validateNotificationLink({ type, channel: 'email_digest', extra: 'ignored' })).toEqual(
        { type, channel: 'email_digest' },
      );
    },
  );

  it.each([
    '<script>',
    'comments',
    'Comments.mention',
    'a..b',
    'a.1b',
    '.a',
    'a.b-',
    'a.b\n',
    'a.b\r',
    'a.b\u2028',
    'a.b\u2029',
    `a.${'b'.repeat(99)}`,
    42,
    true,
    null,
    ['comments.mention'],
  ])('drops an invalid type (%j) independently of a valid channel', (type) => {
    expect(validateNotificationLink({ type, channel: 'email_immediate' })).toEqual({
      channel: 'email_immediate',
    });
  });

  it.each(['sms', '', 42, true, null, ['email_digest']])(
    'drops an invalid channel (%j) independently of a valid type',
    (channel) => {
      expect(validateNotificationLink({ type: 'comments.mention', channel })).toEqual({
        type: 'comments.mention',
      });
    },
  );

  it('accepts absent params', () => {
    expect(validateNotificationLink({})).toEqual({});
  });
});

describe('notification type labels (WK3)', () => {
  it('names the closed-without-merging pull request notification', () => {
    expect(notificationTypes['tasks.pr_closed_unmerged']).toEqual({
      label: 'PR closed without merging',
      class: 'action_item',
    });
  });
});
