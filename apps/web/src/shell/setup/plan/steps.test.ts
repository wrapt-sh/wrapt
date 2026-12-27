import { describe, expect, it } from 'vitest';
import { acknowledgeFolders, blankPlan, withUse, type SetupPlan } from './plan';
import { invitesWait, setupSteps } from './steps';

const ids = (plan: SetupPlan, accounts: Parameters<typeof setupSteps>[1] = []) =>
  setupSteps(plan, accounts).map((s) => s.id);
const team = (over: Partial<SetupPlan> = {}): SetupPlan => ({
  ...withUse(blankPlan(), 'team'),
  payer: 'company_account',
  invites: ['lena.brandt@wrapt.example'],
  ...over,
});

describe('setupSteps: what setup will do, on Review and in the apply', () => {
  it('just me: the account, the folders, each AI account, the end', () => {
    const plan = acknowledgeFolders(withUse(blankPlan(), 'solo'));
    expect(ids(plan, ['claude', 'opencode-openai'])).toEqual([
      ...['account', 'agents', 'ai:claude', 'ai:opencode-openai', 'finish'],
    ]);
  });

  it('has no folders step without the acknowledgement', () => {
    expect(ids(withUse(blankPlan(), 'solo'))).toEqual(['account', 'finish']);
  });

  it('always on: no folders, nobody to invite, nobody else to pay', () => {
    expect(ids(withUse(blankPlan(), 'always'), ['codex'])).toEqual([
      ...['account', 'ai:codex', 'finish'],
    ]);
  });

  it('a team: who pays after the accounts, then the invites', () => {
    expect(ids(team(), ['claude'])).toEqual([
      ...['account', 'ai:claude', 'payer', 'invites', 'finish'],
    ]);
    expect(ids(team({ payer: 'pooled_seats', payerAccepted: true }))).toEqual([
      ...['account', 'payer', 'invites', 'finish'],
    ]);
    expect(ids(team({ invites: [] }), ['claude'])).not.toContain('invites');
  });

  it('a company account that does not exist yet: neither who pays nor invites', () => {
    expect(invitesWait(team(), [])).toBe(true);
    expect(ids(team())).toEqual(['account', 'finish']);
  });

  it('a company account the server already has is enough', () => {
    expect(invitesWait(team(), [], true)).toBe(false);
    expect(setupSteps(team(), [], true).map((s) => s.id)).toContain('payer');
  });

  it('keeps the order of the accounts, whatever order they were added in', () => {
    const plan = withUse(blankPlan(), 'always');
    expect(ids(plan, ['opencode-openai', 'codex', 'opencode-anthropic', 'claude'])).toEqual([
      ...['account', 'ai:claude', 'ai:codex', 'ai:opencode-anthropic', 'ai:opencode-openai'],
      'finish',
    ]);
  });

  it('requires the account and the end only', () => {
    const steps = setupSteps(team(), ['claude']);
    expect(steps.filter((s) => s.required).map((s) => s.id)).toEqual(['account', 'finish']);
  });

  it('names each step as the mockup does', () => {
    const plan = acknowledgeFolders(withUse(blankPlan(), 'solo'));
    expect(setupSteps(plan, ['claude', 'codex', 'opencode-anthropic']).map((s) => s.title)).toEqual(
      [
        'Setting up your Wrapt',
        'Turning on folders for agents',
        'Connecting Claude Code',
        'Connecting Codex',
        'Connecting OpenCode',
        'Finishing',
      ],
    );
    expect(setupSteps(team(), ['claude']).map((s) => s.title)).toEqual([
      'Setting up your Wrapt',
      'Connecting Claude Code',
      'Setting who pays for AI',
      'Inviting people',
      'Finishing',
    ]);
  });
});
