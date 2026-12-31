import { describe, expect, it } from 'vitest';
import { mockInbox } from '@/mocks/inbox';
import { MOCK_USERS } from '@/mocks/fixtures';
import type { InboxItem } from './api';
import { primaryActionDisabled, primaryActionLabel, primaryActionTarget } from './primary-action';

const item = [...(mockInbox.items.get(MOCK_USERS[0]?.user.id ?? '')?.values() ?? [])][0];
if (!item) throw new Error('Missing Inbox fixture');

describe('shared Home and Inbox primary actions @SHL-FR-41', () => {
  it.each(['review.request', 'review.apply_failed'])(
    'opens the proposal source for %s @SHL-FR-41 @SHL-FR-53',
    (type_id) => {
      expect(
        primaryActionTarget(
          { ...item, type_id, primary_action: 'review', subject_ref: 'T-1', source_ref: 'PC-4' },
          false,
        ),
      ).toEqual({ kind: 'navigate', href: '/inbox/review?item=PC-4' });
    },
  );

  it('encodes the review source @SHL-FR-41 @SHL-FR-53', () => {
    expect(
      primaryActionTarget(
        { ...item, type_id: 'review.request', primary_action: 'review', source_ref: 'PC-4#change' },
        false,
      ),
    ).toEqual({ kind: 'navigate', href: '/inbox/review?item=PC-4%23change' });
  });

  it('opens the subject for other review actions, such as an approval in a thread @SHL-FR-41 @SHL-FR-53', () => {
    expect(
      primaryActionTarget(
        {
          ...item,
          type_id: 'tasks.review',
          primary_action: 'review',
          subject_ref: 'T-1',
          source_ref: 'PC-4',
        },
        false,
      ),
    ).toEqual({ kind: 'navigate', href: '/r/T-1' });
  });

  it.each(['review.request', 'review.apply_failed'])(
    'falls back to the subject when %s has no proposal source @SHL-FR-41 @SHL-FR-53',
    (type_id) => {
      for (const source_ref of [null, 'TH-7']) {
        expect(
          primaryActionTarget(
            { ...item, type_id, primary_action: 'review', subject_ref: 'T-1', source_ref },
            false,
          ),
        ).toEqual({ kind: 'navigate', href: '/r/T-1' });
      }
    },
  );

  it.each([
    ['reply', '/r/L-3%2Frun-42#comments'],
    ['review', '/r/L-3%2Frun-42'],
  ] as const)('routes %s and escapes the subject', (primary_action, href) => {
    expect(
      primaryActionTarget({ ...item, subject_ref: 'L-3/run-42', primary_action }, false),
    ).toEqual({ kind: 'navigate', href });
  });
  it('sends create_task to the New task window with the item title and the subject ref', () => {
    expect(
      primaryActionTarget(
        { ...item, title: 'Remove the flag', subject_ref: 'FF-3', primary_action: 'create_task' },
        false,
      ),
    ).toEqual({ kind: 'navigate', href: '/tasks?new=1&from=FF-3&title=Remove%20the%20flag' });
  });
  it('keeps child references and anchors in the subject (F3-1)', () => {
    for (const subject of ['L-3/run-42', 'M-41@01:40', 'N-4#b7f3']) {
      const target = primaryActionTarget(
        { ...item, title: 'Follow up', subject_ref: subject, primary_action: 'create_task' },
        false,
      );
      expect(target).toEqual({
        kind: 'navigate',
        href: `/tasks?new=1&from=${encodeURIComponent(subject)}&title=Follow%20up`,
      });
    }
  });
  it('cuts a long title at a character boundary, never inside a surrogate pair (F3-1)', () => {
    const title = `${'a'.repeat(199)}\u{1F600}tail`;
    const target = primaryActionTarget(
      { ...item, title, subject_ref: 'T-1', primary_action: 'create_task' },
      false,
    );
    if (target.kind !== 'navigate') throw new Error('expected a navigation');
    const sent = new URL(target.href, 'https://wrapt.example').searchParams.get('title');
    expect(sent).toBe('a'.repeat(199));
    const lone = {
      ...item,
      title: 'x\ud83d',
      subject_ref: 'T-1',
      primary_action: 'create_task',
    } as const;
    expect(() => primaryActionTarget(lone, false)).not.toThrow();
  });
  it('opens the subject for Open and for Custom without a renderer', () => {
    for (const primary_action of ['open', 'custom'] as const) {
      expect(primaryActionTarget({ ...item, subject_ref: 'T-1', primary_action }, false)).toEqual({
        kind: 'peek',
        ref: 'T-1',
      });
    }
  });
  it('opens custom detail only when a visible renderer exists', () => {
    expect(primaryActionTarget({ ...item, primary_action: 'custom' }, true)).toEqual({
      kind: 'custom',
    });
  });
  it('opens the Account pool for an unhealthy seat, which has no subject', () => {
    const seat = {
      ...item,
      type_id: 'threads.bucket_unhealthy',
      primary_action: 'open',
      subject_ref: null,
    } as const;
    expect(primaryActionTarget(seat, false)).toEqual({
      kind: 'navigate',
      href: '/admin/threads.pool',
    });
    expect(primaryActionDisabled(seat)).toBe(false);
    expect(primaryActionDisabled({ ...item, primary_action: 'open', subject_ref: null })).toBe(
      true,
    );
  });
  it('opens a proposal that has no subject, such as a post a loop drafted @SHL-FR-41', () => {
    const drafted: InboxItem = {
      ...item,
      type_id: 'review.request',
      primary_action: 'review',
      subject_ref: null,
      source_ref: 'PC-18',
    };
    expect(primaryActionTarget(drafted, false)).toEqual({
      kind: 'navigate',
      href: '/inbox/review?item=PC-18',
    });
    expect(primaryActionDisabled(drafted)).toBe(false);
    expect(primaryActionDisabled({ ...drafted, source_ref: null })).toBe(true);
  });
  it('does nothing for overflow items and items without a subject', () => {
    expect(primaryActionTarget({ ...item, overflow: true }, true)).toEqual({
      kind: 'none',
    });
    expect(primaryActionTarget({ ...item, subject_ref: null }, false)).toEqual({
      kind: 'none',
    });
  });
  it('sends a connection reauth item to the connection, never to peek', () => {
    const id = '0192f3a0-0000-7000-8000-0000000c0002';
    for (const primary_action of ['open', 'custom'] as const) {
      expect(
        primaryActionTarget(
          {
            ...item,
            type_id: 'harness.connection_reauth',
            primary_action,
            subject_ref: `integrations:connection:${id}`,
          },
          false,
        ),
      ).toEqual({ kind: 'connection', id });
    }
  });
  it('keeps a connection reauth item off peek when the subject is unreadable', () => {
    expect(
      primaryActionTarget(
        { ...item, type_id: 'harness.connection_reauth', primary_action: 'open', subject_ref: 'x' },
        false,
      ),
    ).toEqual({ kind: 'connection', id: null });
    expect(
      primaryActionTarget(
        {
          ...item,
          type_id: 'harness.connection_reauth',
          primary_action: 'open',
          subject_ref: null,
        },
        false,
      ),
    ).toEqual({ kind: 'connection', id: null });
  });
});

describe('create_task when the Tasks plugin is not enabled (PL7-0)', () => {
  const create = {
    ...item,
    title: 'Remove the flag',
    subject_ref: 'FF-3',
    primary_action: 'create_task' as const,
  };
  it('offers Create task and the New task route while Tasks is enabled', () => {
    expect(primaryActionLabel(create, true)).toBe('Create task');
    expect(primaryActionTarget(create, false, true).kind).toBe('navigate');
  });
  it('shows Open and only peeks at the subject when Tasks is not enabled', () => {
    expect(primaryActionLabel(create, false)).toBe('Open');
    expect(primaryActionTarget(create, false, false)).toEqual({ kind: 'peek', ref: 'FF-3' });
  });
});
