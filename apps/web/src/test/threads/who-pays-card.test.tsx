import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { setMockFirstInvite } from '@/mocks/first-invite';
import { mockState } from '@/mocks/state';
import { mockThreads } from '@/mocks/threads';
import { open, server, setupThreadsWorld } from './harness';

/*
 * The Who pays card at the top of Admin > Account pool (OV5d, ADR-0125 section 7; mockup
 * `fiWhoPaysCard`): the current choice, who chose it and when, and Change, which opens the same
 * choice as the first-invite checklist in a dialog.
 */
setupThreadsWorld();
beforeEach(() => {
  // No acceptance is recorded yet: the pool fixture's own acceptance would count as one.
  mockThreads.acceptances = [];
});
afterEach(() => {
  server.resetHandlers();
});

const POOL = '/admin/threads.pool';
const card = async () => within(await screen.findByRole('region', { name: 'Who pays' }));
const ACCEPT =
  "I accept that pooled accounts are shared by everyone on this Wrapt, under each provider's terms.";

describe('Who pays card', () => {
  it('says nobody has chosen yet, with Choose', async () => {
    await open(POOL);
    const who = await card();
    expect(await who.findByText('Not chosen yet')).toBeVisible();
    expect(
      who.getByText(
        /Nobody has chosen who pays for the AI accounts\. The first invite waits for this choice\./,
      ),
    ).toBeVisible();
    expect(who.getByRole('button', { name: 'Choose' })).toBeEnabled();
  });

  it('shows the choice, who chose it by name and when, and the personal-seats sentence', async () => {
    setMockFirstInvite({
      payer: { choice: 'company_account', chosenBy: 'Maya Lind', chosenAt: '2026-12-02T10:42:00Z' },
    });
    await open(POOL);
    const who = await card();
    expect(await who.findByText('Company account')).toBeVisible();
    expect(who.getByText(/Chosen by Maya Lind, 2 Dec 2026, /)).toBeVisible();
    expect(
      who.getByText(/Your own personal AI seats stay personal; they are never pooled/),
    ).toBeVisible();
    expect(who.getByRole('button', { name: 'Change' })).toBeVisible();
  });

  it('changes the choice in a dialog and the card follows', async () => {
    setMockFirstInvite({
      payer: { choice: 'company_account', chosenBy: 'Maya Lind', chosenAt: '2026-12-02T10:42:00Z' },
    });
    await open(POOL);
    const user = userEvent.setup();
    const who = await card();
    await user.click(await who.findByRole('button', { name: 'Change' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Who pays for AI accounts' }));
    expect(
      dialog.getByText('The choice applies to the whole instance. Admins can change it any time.'),
    ).toBeVisible();
    expect(await dialog.findByRole('radio', { name: /Company account/ })).toBeChecked();
    expect(dialog.getByRole('radio', { name: /Everyone brings their own/ })).toBeDisabled();
    await user.click(dialog.getByRole('radio', { name: /Pooled seats/ }));
    // Without the acceptance it says so and sends nothing.
    await user.click(dialog.getByRole('button', { name: 'Save choice' }));
    expect(await dialog.findByText('Tick the acceptance to choose pooled seats.')).toBeVisible();
    await user.click(dialog.getByText(ACCEPT));
    await user.click(dialog.getByRole('button', { name: 'Save choice' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(await who.findByText('Pooled seats')).toBeVisible();
    expect(mockState.firstInvite.acceptance?.reference).toBe('first-invite checklist');
  });

  it('refuses Company account with its reason when no organization seat exists', async () => {
    setMockFirstInvite({ companySeat: false });
    await open(POOL);
    const user = userEvent.setup();
    await user.click(await (await card()).findByRole('button', { name: 'Choose' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Who pays for AI accounts' }));
    const company = await dialog.findByRole('radio', { name: /Company account/ });
    expect(company).toBeDisabled();
    expect(company).toHaveAccessibleDescription(/Add an organization seat to the pool first/);
  });

  it('asks to confirm the sign-in when the first acceptance needs it', async () => {
    mockState.stepUpRequired = true;
    await open(POOL);
    const user = userEvent.setup();
    await user.click(await (await card()).findByRole('button', { name: 'Choose' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Who pays for AI accounts' }));
    await user.click(await dialog.findByRole('radio', { name: /Pooled seats/ }));
    await user.click(dialog.getByText(ACCEPT));
    await user.click(dialog.getByRole('button', { name: 'Save choice' }));
    expect(await dialog.findByText("Confirm it's you")).toBeVisible();
  });
});
