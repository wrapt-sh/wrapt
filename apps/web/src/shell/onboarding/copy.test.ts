import { describe, expect, it } from 'vitest';
import {
  introLabel,
  inviteMemberNote,
  providerOfStep,
  stepActionLabels,
  stepHint,
  stepOfProvider,
  stepProviderName,
  stepWaitsFor,
  STEP_COPY,
} from './copy';

describe('providerOfStep', () => {
  it('uses the copy for a known step', () => {
    expect(providerOfStep({ id: 'github', provider: 'github_user' })).toBe('github_user');
    expect(providerOfStep({ id: 'google', provider: null })).toBe('google');
  });

  it('falls back to the server provider for an unfamiliar step, then to the id', () => {
    expect(providerOfStep({ id: 'slack-user', provider: 'slack' })).toBe('slack');
    expect(providerOfStep({ id: 'slack', provider: null })).toBe('slack');
  });
});

describe('stepOfProvider', () => {
  const steps = [
    { id: 'google', provider: 'google' },
    { id: 'slack-user', provider: 'slack' },
  ];

  it('maps a known provider through the copy', () => {
    expect(stepOfProvider('github_user', steps)).toBe('github');
  });

  it('maps an unfamiliar provider to the server step that connects it', () => {
    expect(stepOfProvider('slack', steps)).toBe('slack-user');
  });

  it('keeps the provider id otherwise, so Google stays the google step', () => {
    expect(stepOfProvider('google', steps)).toBe('google');
    expect(stepOfProvider('other')).toBe('other');
  });
});

describe('the copy table', () => {
  it('has no entry for a step a plugin or the instance adds', () => {
    expect(Object.keys(STEP_COPY).sort()).toEqual(['email', 'github', 'google', 'granola']);
  });

  it('makes the email step wait for google', () => {
    expect(STEP_COPY['email']?.waitsFor).toBe('google');
  });
});

describe('the step view fills what the copy does not', () => {
  const view = {
    id: 'acme',
    title: 'Add your Acme token',
    provider_name: 'Acme',
    action_label: 'Add the token',
    hint: 'Write-only.',
    waits_for: 'google',
    icon: 'key',
  };
  const bare = {
    id: 'acme',
    title: 'Add your Acme token',
    provider_name: null,
    action_label: null,
    hint: null,
    waits_for: null,
    icon: null,
  };

  it('takes name, label, hint and wait from the step view', () => {
    expect(stepProviderName(view)).toBe('Acme');
    expect(stepActionLabels(view)).toEqual({ label: 'Add the token', reconnect: 'Reconnect' });
    expect(stepHint(view)).toBe('Write-only.');
    expect(stepWaitsFor(view)).toBe('google');
  });

  it('falls back to the title, Connect and nothing', () => {
    expect(stepProviderName(bare)).toBe('Add your Acme token');
    expect(stepActionLabels(bare)).toEqual({ label: 'Connect', reconnect: 'Reconnect' });
    expect(stepHint(bare)).toBeUndefined();
    expect(stepWaitsFor(bare)).toBeUndefined();
  });

  it('keeps the copy for a core step', () => {
    expect(stepProviderName({ ...bare, id: 'google', provider_name: 'Other' })).toBe('Google');
    expect(stepWaitsFor({ ...bare, id: 'email' })).toBe('google');
    expect(stepHint({ ...bare, id: 'email' })).toBe(
      'You can turn it on later in Settings, My connections.',
    );
  });
});

describe('introLabel', () => {
  it('counts the required steps', () => {
    expect(introLabel(0)).toBe('Nothing to set up. You can connect accounts later in Settings.');
    expect(introLabel(1)).toBe('One quick step, once. You can change it later in Settings.');
    expect(introLabel(2)).toBe('Two quick steps, once. You can change them later in Settings.');
    expect(introLabel(4)).toBe('4 quick steps, once. You can change them later in Settings.');
  });
});

describe('inviteMemberNote', () => {
  const step = (id: string, provider: string | null, required: boolean, name?: string) => ({
    id,
    title: `Step ${id}`,
    provider,
    required,
    ...(name ? { provider_name: name } : {}),
  });

  it('names the providers of two required steps', () => {
    const steps = [step('google', 'google', true), step('orbit', 'orbit', true, 'Orbit')];
    expect(inviteMemberNote(steps)).toBe(
      'Members must use a Workspace account and connect Google and Orbit after signing in.',
    );
  });

  it('names one provider, and lists a provider once', () => {
    const steps = [step('google', 'google', true), step('email', 'google', true)];
    expect(inviteMemberNote(steps)).toBe(
      'Members must use a Workspace account and connect Google after signing in.',
    );
  });

  it('separates three providers with commas', () => {
    const steps = [
      step('google', 'google', true),
      step('orbit', 'orbit', true, 'Orbit'),
      step('acme', 'acme', true, 'Acme'),
    ];
    expect(inviteMemberNote(steps)).toBe(
      'Members must use a Workspace account and connect Google, Orbit and Acme after signing in.',
    );
  });

  it('falls back to the generic line with no required provider step', () => {
    expect(inviteMemberNote([])).toBe(
      'Members must use a Workspace account and finish the required setup steps after signing in.',
    );
    expect(inviteMemberNote([step('google', 'google', false), step('granola', null, true)])).toBe(
      'Members must use a Workspace account and finish the required setup steps after signing in.',
    );
  });
});
