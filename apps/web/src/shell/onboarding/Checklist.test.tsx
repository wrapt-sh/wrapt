import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { Checklist, type ChecklistProps } from './Checklist';
import type { OnboardingStep, OnboardingView } from './types';

const google = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
  id: 'google',
  title: 'Connect Google',
  required: true,
  status: 'todo',
  account: null,
  connection_id: null,
  reason: null,
  owner: 'core',
  policy: 'required',
  kind: 'connection',
  provider: 'google',
  description: null,
  ...over,
});
const orbit = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
  id: 'orbit',
  title: 'Add your personal Orbit key',
  required: true,
  status: 'todo',
  account: null,
  connection_id: null,
  reason: null,
  owner: 'core',
  policy: 'required',
  kind: 'connection',
  provider: 'orbit',
  description: 'Your agent threads use this key to read and write Orbit as you.',
  provider_name: 'Orbit',
  action_label: 'Add your Orbit key',
  hint: 'You enter the base URL and a token. The token is write-only: Wrapt never shows it back.',
  waits_for: 'google',
  icon: 'key',
  ...over,
});
const granola = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
  id: 'granola',
  title: 'Share your Granola notes with Wrapt',
  required: false,
  status: 'todo',
  account: null,
  connection_id: null,
  reason: null,
  owner: 'meetings',
  policy: 'optional',
  kind: 'self_report',
  provider: null,
  description: null,
  ...over,
});
const github = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
  id: 'github',
  title: 'Connect your GitHub account',
  required: false,
  status: 'todo',
  account: null,
  connection_id: null,
  reason: null,
  owner: 'core',
  policy: 'optional',
  kind: 'connection',
  provider: 'github_user',
  description: null,
  ...over,
});
const email = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
  id: 'email',
  title: 'Send email from your Gmail',
  required: false,
  status: 'todo',
  account: null,
  connection_id: null,
  reason: null,
  owner: 'core',
  policy: 'optional',
  kind: 'connection',
  provider: 'google',
  description: null,
  ...over,
});
const view = (steps: OnboardingStep[], over: Partial<OnboardingView> = {}): OnboardingView => ({
  state: 'pending',
  required: true,
  can_complete: false,
  steps,
  ...over,
});

function setup(v: OnboardingView, props: Partial<ChecklistProps> = {}) {
  const handlers = { onAction: vi.fn(), onTick: vi.fn(), onContinue: vi.fn(), onSkip: vi.fn() };
  const result = render(<Checklist view={v} {...handlers} {...props} />);
  return { ...handlers, ...result };
}
const step = (id: string) => {
  const el = document.querySelector<HTMLElement>(`[data-step="${id}"]`);
  if (!el) throw new Error(`no step ${id}`);
  return within(el);
};

describe('Checklist (mockup obChecklist)', () => {
  it('shows the title, the intro and the steps of the server in order, numbered', () => {
    setup(view([google(), orbit(), granola()]));
    expect(screen.getByRole('heading', { level: 1, name: 'Set up Wrapt' })).toBeVisible();
    expect(
      screen.getByText('Two quick steps, once. You can change them later in Settings.'),
    ).toBeVisible();
    const items = screen.getAllByRole('listitem');
    expect(items).toHaveLength(3);
    expect(items.map((li) => within(li).getByRole('heading').textContent)).toEqual([
      'Connect Google',
      'Add your personal Orbit key',
      'Share your Granola notes with Wrapt',
    ]);
    expect(items.map((li) => li.querySelector('span[aria-hidden]')?.textContent)).toEqual([
      '1',
      '2',
      '3',
    ]);
    expect(
      screen.getByText(
        'Wrapt uses your calendar to find meetings and Google Meet recordings in Drive to transcribe them.',
      ),
    ).toBeVisible();
    expect(screen.getByText('Calendar: read events')).toBeVisible();
    expect(screen.getByText('Meet recordings: read in Drive')).toBeVisible();
    expect(screen.getByText('Wrapt never reads your email.')).toBeVisible();
    expect(
      screen.getByText('Your agent threads use this key to read and write Orbit as you.'),
    ).toBeVisible();
  });

  describe('status pills', () => {
    it('says To do for a step not started', () => {
      setup(view([google(), orbit()]));
      expect(step('google').getByText('To do')).toBeVisible();
    });

    it('says Connected as <account> and marks the number done', () => {
      setup(view([google({ status: 'connected', account: 'maya@wrapt.example' }), orbit()]));
      expect(step('google').getByText('Connected as maya@wrapt.example')).toBeVisible();
      expect(step('google').queryByRole('button')).toBeNull();
    });

    it('says Needs reconnect and offers Reconnect Google', () => {
      setup(view([google({ status: 'needs_reconnect', connection_id: 'c-1' }), orbit()]));
      expect(step('google').getByText('Needs reconnect')).toBeVisible();
      expect(step('google').getByRole('button', { name: 'Reconnect Google' })).toBeEnabled();
      expect(step('google').queryByRole('button', { name: 'Connect Google' })).toBeNull();
    });

    it('says Not available here for an unavailable provider and offers no button', () => {
      setup(view([google({ status: 'unavailable', required: false }), orbit()]));
      expect(step('google').getByText('Not available here')).toBeVisible();
      expect(step('google').queryByRole('button')).toBeNull();
    });
  });

  describe('progress', () => {
    it('counts the required steps done', () => {
      setup(view([google({ status: 'connected' }), orbit(), granola()]));
      expect(screen.getByText('1 of 2 required steps done')).toBeVisible();
      const bar = screen.getByRole('progressbar', { name: 'Required steps' });
      expect(bar).toHaveAttribute('aria-valuenow', '1');
      expect(bar).toHaveAttribute('aria-valuemax', '2');
      expect(bar.firstElementChild).toHaveStyle({ width: '50%' });
    });

    it('does not count an unavailable step, and Granola is optional', () => {
      setup(view([google({ status: 'unavailable', required: false }), orbit(), granola()]));
      expect(screen.getByText('0 of 1 required steps done')).toBeVisible();
    });

    it('is full when no step is required', () => {
      setup(view([google({ status: 'unavailable', required: false })], { can_complete: true }));
      expect(screen.getByText('0 of 0 required steps done')).toBeVisible();
      expect(screen.getByRole('progressbar').firstElementChild).toHaveStyle({ width: '100%' });
    });
  });

  describe('the Orbit step waits for Google', () => {
    it('is disabled with a hint while Google is to do', () => {
      setup(view([google(), orbit()]));
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeDisabled();
      expect(step('orbit').getByText('Connect Google first.')).toBeVisible();
    });

    it('is disabled while Google needs reconnect', () => {
      setup(view([google({ status: 'needs_reconnect' }), orbit()]));
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeDisabled();
    });

    it('is enabled once Google is connected, with the write-only hint', async () => {
      const { onAction } = setup(view([google({ status: 'connected' }), orbit()]));
      const button = step('orbit').getByRole('button', { name: 'Add your Orbit key' });
      expect(button).toBeEnabled();
      expect(step('orbit').queryByText('Connect Google first.')).toBeNull();
      expect(
        step('orbit').getByText(
          'You enter the base URL and a token. The token is write-only: Wrapt never shows it back.',
        ),
      ).toBeVisible();
      await userEvent.click(button);
      expect(onAction).toHaveBeenCalledWith(expect.objectContaining({ id: 'orbit' }));
    });

    it('is enabled when Google is not available here (a stack without Google can finish Orbit)', () => {
      setup(view([google({ status: 'unavailable', required: false }), orbit()]));
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeEnabled();
      expect(step('orbit').queryByText('Connect Google first.')).toBeNull();
    });
  });

  describe('a step that waits for another, from the step view', () => {
    const acme = (over: Partial<OnboardingStep> = {}): OnboardingStep =>
      orbit({
        id: 'acme',
        title: 'Add your Acme token',
        provider: 'acme',
        provider_name: 'Acme',
        action_label: 'Add your Acme token',
        hint: 'The token is write-only.',
        waits_for: 'github',
        icon: null,
        description: 'Agents use the token as you.',
        ...over,
      });

    it('waits for a required step named by waits_for and says which', () => {
      setup(view([google({ status: 'connected' }), github({ required: true }), acme()]));
      expect(step('acme').getByRole('button', { name: 'Add your Acme token' })).toBeDisabled();
      expect(step('acme').getByText('Connect GitHub first.')).toBeVisible();
      expect(step('acme').getByText('Agents use the token as you.')).toBeVisible();
      expect(step('acme').getByText('The token is write-only.')).toBeVisible();
      expect(step('acme').queryByRole('img')).toBeNull();
    });

    it('is free when the step waited for is optional, settled or absent', () => {
      setup(view([google({ status: 'connected' }), github(), acme()]));
      expect(step('acme').getByRole('button', { name: 'Add your Acme token' })).toBeEnabled();
    });

    it('keeps the key icon only for icon `key`', () => {
      setup(view([google({ status: 'connected' }), orbit(), acme({ waits_for: null })]));
      expect(step('orbit').getByRole('button').querySelector('svg')).not.toBeNull();
      expect(step('acme').getByRole('button').querySelector('svg')).toBeNull();
    });

    it('offers Reconnect when it does not wait, and the plain label when it does', () => {
      setup(
        view([
          google({ status: 'connected' }),
          orbit({ status: 'needs_reconnect', connection_id: 'c-1' }),
          acme({ id: 'acme', status: 'needs_reconnect', connection_id: 'c-2', waits_for: null }),
        ]),
      );
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeEnabled();
      expect(step('acme').getByRole('button', { name: 'Reconnect' })).toBeEnabled();
    });
  });

  describe('the intro follows the number of required steps', () => {
    it.each([
      [[google()], 'One quick step, once. You can change it later in Settings.'],
      [
        [google(), orbit(), github({ required: true })],
        '3 quick steps, once. You can change them later in Settings.',
      ],
      [
        [google({ status: 'unavailable', required: false })],
        'Nothing to set up. You can connect accounts later in Settings.',
      ],
    ])('says it for %#', (steps, text) => {
      setup(view(steps));
      expect(screen.getByText(text)).toBeVisible();
    });
  });

  describe('Granola, the optional step', () => {
    it('shows the Optional tag and Done, and ticks it', async () => {
      const { onTick } = setup(view([google(), orbit(), granola()]));
      expect(step('granola').getByText('Optional')).toBeVisible();
      await userEvent.click(step('granola').getByRole('button', { name: 'Done' }));
      expect(onTick).toHaveBeenCalledWith(expect.objectContaining({ id: 'granola' }), true);
    });

    it('shows Done, undo once ticked, and unticks it', async () => {
      const { onTick } = setup(view([google(), orbit(), granola({ status: 'done' })]));
      await userEvent.click(step('granola').getByRole('button', { name: 'Done, undo' }));
      expect(onTick).toHaveBeenCalledWith(expect.objectContaining({ id: 'granola' }), false);
    });

    it('does not count toward the progress', () => {
      setup(view([google(), orbit(), granola({ status: 'done' })]));
      expect(screen.getByText('0 of 2 required steps done')).toBeVisible();
    });
  });

  it('draws a connection step it has no copy for, with no provider, as a title and a status, no button', () => {
    setup(
      view([
        google({ status: 'connected' }),
        {
          ...orbit({
            id: 'slack',
            title: 'Connect Slack',
            status: 'todo',
            provider: null,
            description: null,
            action_label: null,
            hint: null,
            waits_for: null,
            icon: null,
          }),
        },
      ]),
    );
    expect(step('slack').getByRole('heading', { name: 'Connect Slack' })).toBeVisible();
    expect(step('slack').getByText('To do')).toBeVisible();
    expect(step('slack').queryByRole('button')).toBeNull();
    expect(screen.getByText('1 of 2 required steps done')).toBeVisible();
  });

  describe('steps this build has no copy for (OS6e)', () => {
    const slack = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
      id: 'slack',
      title: 'Connect Slack',
      required: true,
      status: 'todo',
      account: null,
      connection_id: null,
      reason: null,
      owner: 'slack',
      policy: 'required',
      kind: 'connection',
      provider: 'slack',
      description: 'Post meeting summaries to Slack.',
      ...over,
    });
    const survey = (over: Partial<OnboardingStep> = {}): OnboardingStep => ({
      id: 'survey',
      title: 'Fill in the team survey',
      required: true,
      status: 'todo',
      account: null,
      connection_id: null,
      reason: null,
      owner: 'people',
      policy: 'required',
      kind: 'self_report',
      provider: null,
      description: 'Two questions about how you like to work.',
      ...over,
    });

    it('draws an unfamiliar connection step from the server: description and a Connect button', async () => {
      const user = userEvent.setup();
      const { onAction } = setup(view([google({ status: 'connected' }), slack()]));
      expect(step('slack').getByText('Post meeting summaries to Slack.')).toBeVisible();
      await user.click(step('slack').getByRole('button', { name: 'Connect' }));
      expect(onAction).toHaveBeenCalledWith(
        expect.objectContaining({ id: 'slack', provider: 'slack' }),
      );
    });

    it('offers Reconnect for an unfamiliar connection step that needs it', () => {
      setup(view([slack({ status: 'needs_reconnect', connection_id: 'c-1' })]));
      expect(step('slack').getByRole('button', { name: 'Reconnect' })).toBeEnabled();
    });

    it('draws an unfamiliar self-report step with Done and undo', async () => {
      const user = userEvent.setup();
      const { onTick, rerender } = setup(view([survey()]));
      expect(step('survey').getByText('Two questions about how you like to work.')).toBeVisible();
      await user.click(step('survey').getByRole('button', { name: 'Done' }));
      expect(onTick).toHaveBeenCalledWith(expect.objectContaining({ id: 'survey' }), true);
      rerender(
        <Checklist
          view={view([survey({ status: 'done' })])}
          onAction={vi.fn()}
          onTick={onTick}
          onContinue={vi.fn()}
        />,
      );
      await user.click(step('survey').getByRole('button', { name: 'Done, undo' }));
      expect(onTick).toHaveBeenLastCalledWith(expect.objectContaining({ id: 'survey' }), false);
    });

    it('does not wait for Google', () => {
      setup(view([google(), slack()]));
      expect(step('slack').getByRole('button', { name: 'Connect' })).toBeEnabled();
    });
  });

  describe('Skip (OS6e)', () => {
    const buttons = (id: string) =>
      step(id)
        .queryAllByRole('button')
        .map((b) => b.textContent);

    it('shows on optional steps, connection and self-report alike, and calls onSkip', async () => {
      const user = userEvent.setup();
      const { onSkip } = setup(view([google(), orbit(), granola(), github()]));
      expect(buttons('github')).toContain('Skip');
      expect(buttons('granola')).toContain('Skip');
      await user.click(step('granola').getByRole('button', { name: 'Skip' }));
      expect(onSkip).toHaveBeenCalledWith(expect.objectContaining({ id: 'granola' }));
    });

    it('never shows on a required step', () => {
      setup(view([google(), orbit(), granola({ required: true, policy: 'required' })]));
      expect(buttons('google')).not.toContain('Skip');
      expect(buttons('orbit')).not.toContain('Skip');
      expect(buttons('granola')).not.toContain('Skip');
    });

    it('is not shown once the step is done', () => {
      setup(view([google(), granola({ status: 'done' }), github({ status: 'connected' })]));
      expect(buttons('granola')).not.toContain('Skip');
      expect(buttons('github')).not.toContain('Skip');
    });
  });

  describe('policy-aware sequencing (OS6e)', () => {
    it('mixed policy: Google optional frees Orbit, and the person can finish', async () => {
      const user = userEvent.setup();
      const { onContinue } = setup(
        view([google({ required: false, policy: 'optional' }), orbit({ status: 'connected' })], {
          can_complete: true,
        }),
      );
      expect(step('google').getByText('Optional')).toBeVisible();
      expect(screen.getByText('1 of 1 required steps done')).toBeVisible();
      await user.click(screen.getByRole('button', { name: 'Continue to Wrapt' }));
      expect(onContinue).toHaveBeenCalledTimes(1);
    });

    it('Google optional and not done does not lock Orbit', () => {
      setup(view([google({ required: false, policy: 'optional' }), orbit()]));
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeEnabled();
      expect(step('orbit').queryByText('Connect Google first.')).toBeNull();
    });

    it('Google required and not done still locks Orbit', () => {
      setup(view([google(), orbit()]));
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeDisabled();
    });

    it('no Google step in the list does not lock Orbit', () => {
      setup(view([orbit()]));
      expect(step('orbit').getByRole('button', { name: 'Add your Orbit key' })).toBeEnabled();
    });

    it('a view with no required step enables Continue and shows the progress bar complete', () => {
      setup(
        view([google({ required: false, policy: 'optional' }), granola()], { can_complete: true }),
      );
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeEnabled();
      const bar = screen.getByRole('progressbar', { name: 'Required steps' });
      expect(bar).toHaveAttribute('aria-valuenow', '1');
      expect(bar).toHaveAttribute('aria-valuemax', '1');
      expect(bar.firstElementChild).toHaveStyle({ width: '100%' });
    });
  });

  describe('Continue to Wrapt', () => {
    it('is disabled with the fine print until the server says it can complete', () => {
      setup(view([google(), orbit()]));
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeDisabled();
      expect(screen.getByText('Continue unlocks when the required steps are done.')).toBeVisible();
    });

    it('is enabled when can_complete, without the fine print, and calls onContinue', async () => {
      const { onContinue } = setup(
        view([google({ status: 'connected' }), orbit({ status: 'connected' })], {
          can_complete: true,
        }),
      );
      const button = screen.getByRole('button', { name: 'Continue to Wrapt' });
      expect(button).toBeEnabled();
      expect(screen.queryByText('Continue unlocks when the required steps are done.')).toBeNull();
      await userEvent.click(button);
      expect(onContinue).toHaveBeenCalledTimes(1);
    });

    it('is disabled while busy', () => {
      setup(view([google({ status: 'connected' })], { can_complete: true }), { busy: true });
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeDisabled();
    });

    it('names the steps a 409 found missing', () => {
      setup(view([google(), orbit()]), { missing: ['google', 'orbit'] });
      expect(
        screen.getByText(
          'Finish the required steps first: Connect Google, Add your personal Orbit key.',
        ),
      ).toBeVisible();
    });
  });

  describe('notes under a step', () => {
    it('shows an error passed for the step', () => {
      setup(view([google(), orbit()]), { errors: { google: 'Access was not granted.' } });
      expect(step('google').getByRole('alert')).toHaveTextContent('Access was not granted.');
      expect(step('orbit').queryByRole('alert')).toBeNull();
    });

    it('shows the reason the server holds for a step that needs reconnect', () => {
      setup(view([google({ status: 'needs_reconnect', reason: 'scope_missing' }), orbit()]));
      expect(step('google').getByRole('alert')).toHaveTextContent(
        'A required permission was not granted.',
      );
    });

    it('lets a local error win over the server reason', () => {
      setup(view([google({ reason: 'scope_missing' }), orbit()]), {
        errors: { google: 'Access was not granted.' },
      });
      expect(step('google').getByRole('alert')).toHaveTextContent('Access was not granted.');
    });

    it('shows no note for a reason the client has no text for', () => {
      setup(view([google({ reason: 'something_new' }), orbit()]));
      expect(step('google').queryByRole('alert')).toBeNull();
    });
  });

  describe('the optional GitHub step', () => {
    it('shows the Optional tag, the copy and Connect GitHub, with no status pill', () => {
      setup(view([google(), orbit(), granola(), github()]));
      const gh = step('github');
      expect(gh.getByRole('heading', { name: 'Connect your GitHub account' })).toBeVisible();
      expect(gh.getByText('Optional')).toBeVisible();
      expect(
        gh.getByText(
          'Wrapt uses your GitHub account only to show your name on your pull requests and commits, and keeps no GitHub access token.',
        ),
      ).toBeVisible();
      expect(gh.getByRole('button', { name: 'Connect GitHub' })).toBeEnabled();
      expect(gh.queryByText('To do')).toBeNull();
      // It does not count toward the required steps, and has no Done tick.
      expect(screen.getByText('0 of 2 required steps done')).toBeVisible();
      expect(gh.queryByRole('button', { name: 'Done' })).toBeNull();
    });

    it('starts the connection with the step and never ticks', async () => {
      const user = userEvent.setup();
      const { onAction, onTick } = setup(view([google(), orbit(), granola(), github()]));
      await user.click(step('github').getByRole('button', { name: 'Connect GitHub' }));
      expect(onAction).toHaveBeenCalledTimes(1);
      expect(onAction.mock.calls[0]?.[0]).toMatchObject({ id: 'github', status: 'todo' });
      expect(onTick).not.toHaveBeenCalled();
    });

    it('shows Connected as the login and no button once connected', () => {
      setup(
        view([
          google(),
          orbit(),
          granola(),
          github({ status: 'connected', account: 'mo-example' }),
        ]),
      );
      expect(step('github').getByText('Connected as mo-example')).toBeVisible();
      expect(step('github').queryByRole('button')).toBeNull();
    });

    it('offers Reconnect GitHub when the connection needs reconnect', () => {
      setup(view([google(), orbit(), github({ status: 'needs_reconnect' })]));
      expect(step('github').getByText('Needs reconnect')).toBeVisible();
      expect(step('github').getByRole('button', { name: 'Reconnect GitHub' })).toBeEnabled();
    });

    it('shows an error passed for the step, and Continue stays as the server says', () => {
      setup(
        view([google({ status: 'connected' }), orbit({ status: 'connected' }), github()], {
          can_complete: true,
        }),
        { errors: { github: 'Access was not granted.' } },
      );
      expect(step('github').getByRole('alert')).toHaveTextContent('Access was not granted.');
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeEnabled();
    });
  });

  describe('the optional email step (OB4)', () => {
    const DESCRIPTION =
      'Write to customers and partners from Wrapt, sent from your own address. Wrapt only asks to send email you write. It never reads your mail.';

    it('shows the Optional tag, the copy, Enable email, Skip and the hint', () => {
      setup(view([google({ status: 'connected' }), email(), orbit()]));
      const mail = step('email');
      expect(mail.getByRole('heading', { name: 'Send email from your Gmail' })).toBeVisible();
      expect(mail.getByText('Optional')).toBeVisible();
      expect(mail.getByText(DESCRIPTION)).toBeVisible();
      expect(mail.getByRole('button', { name: 'Enable email' })).toBeEnabled();
      expect(mail.getByRole('button', { name: 'Skip' })).toBeEnabled();
      expect(mail.getByText('You can turn it on later in Settings, My connections.')).toBeVisible();
      expect(mail.queryByText('Enabled')).toBeNull();
    });

    it('waits for Google: Enable email is disabled until Google is settled', () => {
      setup(view([google(), email(), orbit()]));
      expect(step('email').getByRole('button', { name: 'Enable email' })).toBeDisabled();
    });

    it('Enable email calls onAction with the step', async () => {
      const user = userEvent.setup();
      const { onAction } = setup(view([google({ status: 'connected' }), email(), orbit()]));
      await user.click(step('email').getByRole('button', { name: 'Enable email' }));
      expect(onAction).toHaveBeenCalledWith(expect.objectContaining({ id: 'email' }));
    });

    it('Skip calls onSkip, and a skipped step shows Skipped and no Skip button', async () => {
      const user = userEvent.setup();
      const onSkip = vi.fn();
      const { rerender } = setup(view([google({ status: 'connected' }), email(), orbit()]), {
        onSkip,
      });
      await user.click(step('email').getByRole('button', { name: 'Skip' }));
      expect(onSkip).toHaveBeenCalledWith(expect.objectContaining({ id: 'email' }));
      rerender(
        <Checklist
          view={view([google({ status: 'connected' }), email(), orbit()])}
          skipped={['email']}
          onAction={vi.fn()}
          onTick={vi.fn()}
          onContinue={vi.fn()}
        />,
      );
      expect(step('email').getByText('Skipped')).toBeVisible();
      expect(step('email').queryByRole('button', { name: 'Skip' })).toBeNull();
      expect(step('email').getByRole('button', { name: 'Enable email' })).toBeEnabled();
    });

    it('is done and shows Enabled when connected, with no buttons', () => {
      setup(view([google({ status: 'connected' }), email({ status: 'connected' }), orbit()]));
      const mail = step('email');
      expect(mail.getByText('Enabled')).toBeVisible();
      expect(mail.queryByRole('button')).toBeNull();
    });

    it('never counts toward the required steps and never gates Continue', () => {
      setup(
        view([google({ status: 'connected' }), email(), orbit({ status: 'connected' })], {
          can_complete: true,
        }),
      );
      expect(screen.getByText('2 of 2 required steps done')).toBeVisible();
      expect(screen.getByRole('button', { name: 'Continue to Wrapt' })).toBeEnabled();
    });

    it('is not shown when the server does not list it', () => {
      setup(view([google(), orbit()]));
      expect(document.querySelector('[data-step="email"]')).toBeNull();
    });

    it('the Google step no longer says it has no access to email', () => {
      setup(view([google(), email(), orbit()]));
      expect(screen.queryByText('No access to your email.')).toBeNull();
      expect(step('google').getByText('Wrapt never reads your email.')).toBeVisible();
    });
  });

  it('has no axe violations in any state', async () => {
    const { container, rerender } = setup(
      view([google({ reason: 'access_denied' }), orbit(), granola(), github()]),
      {
        errors: { google: 'Access was not granted.', github: 'Access was not granted.' },
        missing: ['google'],
      },
    );
    expect(await runAxe(container)).toEqual([]);
    rerender(
      <Checklist
        view={view(
          [
            google({ status: 'connected', account: 'maya@wrapt.example' }),
            orbit({ status: 'needs_reconnect' }),
            granola({ status: 'done' }),
            github({ status: 'connected', account: 'mo-example' }),
          ],
          { can_complete: false },
        )}
        onAction={vi.fn()}
        onTick={vi.fn()}
        onContinue={vi.fn()}
      />,
    );
    expect(await runAxe(container)).toEqual([]);
  });
});
