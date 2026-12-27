import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { raiseMockItem } from '@/mocks/inbox';
import { open, setupAbWorld } from './harness';

setupAbWorld();

const maya = (): string => {
  const entry = MOCK_USERS[0];
  if (!entry) throw new Error('fixture user missing');
  return entry.user.id;
};

const rowOf = async (title: string | RegExp): Promise<HTMLElement> => {
  const grid = await screen.findByRole('grid', { name: 'Inbox items' });
  const cell = await within(grid).findByText(title);
  return cell.closest('[role=row]') as HTMLElement;
};

const raise = (type_id: string, subject_ref: string, title: string, klass = 'alert') =>
  raiseMockItem(maya(), {
    type_id,
    class: klass as never,
    severity: 'warn',
    title,
    body_md: '',
    subject_ref,
    source_ref: null,
    primary_action: 'open',
    dedupe_key: `${type_id}:${subject_ref}`,
    actor_kind: 'system',
    actor_user_id: null,
  });

describe('the ab.* Inbox renderers (DT10b B1)', { timeout: 20_000 }, () => {
  it('ab.srm_alert: the test chip, the problem in words and an Open test link', async () => {
    raise('ab.srm_alert', 'AB-13', 'AB-13 has a sample ratio mismatch: check the assignment');
    await open('/inbox');
    const row = await rowOf(/AB-13 has a sample ratio mismatch/);
    expect(await within(row).findByText(/the arms are not splitting as planned/)).toBeVisible();
    expect(within(row).getByRole('link', { name: 'Open test' })).toHaveAttribute(
      'href',
      '/ab/AB-13',
    );
  });

  it('ab.decision_due: offers Decide', async () => {
    raise('ab.decision_due', 'AB-14', 'AB-14 reached its planned sample: decide', 'decision_due');
    await open('/inbox');
    const row = await rowOf(/AB-14 reached its planned sample/);
    expect(await within(row).findByRole('link', { name: 'Decide' })).toHaveAttribute(
      'href',
      '/ab/AB-14',
    );
  });

  it('ab.review_requested: offers Review test', async () => {
    raise('ab.review_requested', 'AB-16', 'AB-16 is waiting for your review', 'review_request');
    await open('/inbox');
    const row = await rowOf(/AB-16 is waiting for your review/);
    expect(await within(row).findByRole('link', { name: 'Review test' })).toHaveAttribute(
      'href',
      '/ab/AB-16',
    );
  });

  it('ab.flag_stale: links to the flag page', async () => {
    raise('ab.flag_stale', 'FF-3', 'FF-3 has not changed for 30 days: remove it', 'action_item');
    await open('/inbox');
    const row = await rowOf(/FF-3 has not changed/);
    expect(await within(row).findByRole('link', { name: 'Open flag' })).toHaveAttribute(
      'href',
      '/ab/flags/FF-3',
    );
  });
});
