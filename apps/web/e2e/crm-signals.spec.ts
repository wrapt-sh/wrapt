import { expect, test, type Locator } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

// The seeded sample data (CC5a): Kestrel Robotics (an open Inbound deal) has a new buying signal.
test('@CRM-FR-30 open Signals, acknowledge a signal, follow up on a company with an open deal and watch the card line go', async ({
  page,
}) => {
  test.setTimeout(120_000);
  const company = 'Kestrel Robotics';

  await page.goto('/crm');
  const card = page.getByRole('group', { name: company, exact: true });
  await expect(card).toBeVisible();
  // The newest new signal shows as a line on the company's card.
  const cardSignal = card.getByTestId(/^signal-icon-/);
  await expect(cardSignal).toBeVisible();

  const tab = page.getByRole('link', { name: /^Signals/ });
  await expect(tab).toContainText(/\d+ new/);
  const before = Number((await tab.textContent())?.match(/(\d+) new/)?.[1] ?? '0');
  expect(before).toBeGreaterThan(0);
  await tab.click();
  await expect(page).toHaveURL(/\/crm\/signals$/);

  const list = page.getByRole('list', { name: 'Signals', exact: true });
  const newPill = (r: Locator) => r.getByText('New', { exact: true });
  const countIs = async (n: number) =>
    n === 0 ? expect(tab).not.toContainText('new') : expect(tab).toContainText(`${String(n)} new`);

  // Acknowledge a signal of another company: its "New" pill and the tab count drop.
  const other = list
    .getByRole('listitem')
    .filter({ hasText: 'Northwind Logistics' })
    .filter({ has: page.getByText('New', { exact: true }) })
    .first();
  await expect(other).toBeVisible();
  const otherText = (await other.locator('span.min-w-50').first().textContent()) ?? '';
  expect(otherText).not.toBe('');
  await other.hover();
  const acked = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      response.ok() &&
      /signals\/.+(:|%3A)acknowledge/.test(response.url()),
  );
  await other.getByRole('button', { name: 'Acknowledge', exact: true }).click();
  await acked;
  const otherRow = list.getByRole('listitem').filter({ hasText: otherText });
  await expect(newPill(otherRow)).toBeHidden();
  await countIs(before - 1);

  // Follow up on Kestrel Robotics (an open deal): the due date becomes its next action, and the
  // signal is acknowledged with it.
  const row = list
    .getByRole('listitem')
    .filter({ hasText: company })
    .filter({ has: page.getByText('New', { exact: true }) })
    .first();
  await expect(row).toBeVisible();
  await row.hover();
  await row.getByRole('button', { name: 'Follow-up', exact: true }).click();
  const followed = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      response.ok() &&
      /signals\/.+(:|%3A)followUp/.test(response.url()),
  );
  await page.getByRole('button', { name: 'Tomorrow', exact: true }).click();
  await followed;
  await expect(
    list.getByRole('listitem').filter({ hasText: company }).getByText('New', { exact: true }),
  ).toHaveCount(0);
  await countIs(before - 2);

  // Back on the board: the next action shows and the signal line is gone from the card.
  await page.getByRole('link', { name: 'Pipeline', exact: true }).first().click();
  const same = page.getByRole('group', { name: company, exact: true });
  await expect(same).toBeVisible();
  await expect(same).toContainText(/Follow-up/);
  await expect(same.getByTestId(/^signal-icon-/)).toHaveCount(0);
  await expectNoSeriousA11yViolations(page);
});
