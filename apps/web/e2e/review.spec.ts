import { expect, test } from '@playwright/test';
import { expectNoSeriousA11yViolations } from './support/a11y.ts';
import { MAYA_STATE } from './support/users.ts';

test.use({ storageState: MAYA_STATE });

// No ApplyHandler is registered in the seeded server: decisions run in the interim journey.
test('@SHL-FR-60 @SHL-FR-61 the Review tab, filters and missing detail use the real proposals API', async ({
  page,
}) => {
  await page.goto('/');
  // The module rail has no Review button: the queue is the Review tab of
  // Inbox's "Inbox sections" navigation.
  await expect(
    page.getByRole('banner').getByRole('link', { name: 'Review', exact: true }),
  ).toHaveCount(0);
  await page
    .getByRole('banner')
    .getByRole('link', { name: /^Inbox/ })
    .click();
  const review = page
    .getByRole('navigation', { name: 'Inbox sections' })
    .getByRole('link', { name: /^Review(?: \d+)?$/ });
  await expect(review).toHaveAttribute('href', '/inbox/review');

  const pendingResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'GET' &&
      new URL(response.url()).pathname === '/api/v1/review/proposals',
  );
  await review.click();
  const pending = await pendingResponse;
  expect(pending.status()).toBe(200);
  expect([...new URL(pending.url()).searchParams].sort()).toEqual(
    [
      ['reviewer', 'me'],
      ['state', 'pending'],
      ['limit', '50'],
    ].sort(),
  );
  await expect(page).toHaveURL((url) => url.pathname === '/inbox/review');
  // The queue's empty state is a paragraph in the Review list region since the UI3b rebuild.
  await expect(
    page
      .getByRole('region', { name: 'Review list' })
      .getByText('Nothing is waiting for your review', { exact: true }),
  ).toBeVisible();

  await page.getByRole('combobox', { name: 'State', exact: true }).click();
  const anyResponse = page.waitForResponse((response) => {
    const url = new URL(response.url());
    return (
      response.request().method() === 'GET' &&
      url.pathname === '/api/v1/review/proposals' &&
      !url.searchParams.has('state')
    );
  });
  await page.getByRole('option', { name: 'Any state', exact: true }).click();
  const any = await anyResponse;
  expect(any.status()).toBe(200);
  expect([...new URL(any.url()).searchParams].sort()).toEqual(
    [
      ['reviewer', 'me'],
      ['limit', '50'],
    ].sort(),
  );
  await expect(
    page
      .getByRole('region', { name: 'Review list' })
      .getByText('No proposals match these filters', { exact: true }),
  ).toBeVisible();

  const missingResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'GET' &&
      new URL(response.url()).pathname === '/api/v1/review/proposals/PC-999999',
  );
  await page.goto('/inbox/review?item=PC-999999');
  expect((await missingResponse).status()).toBe(404);
  await expect(
    page
      .getByRole('region', { name: 'Proposal detail' })
      .getByRole('heading', { name: 'Proposal not found' }),
  ).toBeVisible();

  await expectNoSeriousA11yViolations(page);
});
