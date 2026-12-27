import { describe, expect, it } from 'vitest';
import {
  acknowledgeFolders,
  blankPlan,
  blankSecrets,
  parseProgress,
  parsePlan,
  serializeProgress,
  withUse,
  type SetupPlan,
  type SetupProgress,
} from './plan';

/** Every field of the plan filled, so a missing one in the round trip shows. */
const full: SetupPlan = {
  version: 'wrapt-setup-plan.v1',
  use: 'team',
  plugins: ['tasks', 'crm', 'not-a-plugin-yet'],
  agents: 'later',
  foldersAcknowledged: false,
  payer: 'pooled_seats',
  payerAccepted: true,
  account: {
    name: 'Maya Lind',
    email: 'maya.lind@wrapt.example',
    team: 'Example Co',
    viaProvider: false,
  },
  invites: ['lena.brandt@wrapt.example'],
};

describe('parsePlan', () => {
  it('gives back the plan it was given', () => {
    expect(parsePlan(JSON.parse(JSON.stringify(full)))).toEqual(full);
    expect(parsePlan(JSON.parse(JSON.stringify(blankPlan())))).toEqual(blankPlan());
  });

  it('keeps a plugin id it does not know: the apply skips what the server does not list', () => {
    expect(parsePlan(full)?.plugins).toContain('not-a-plugin-yet');
  });

  it('drops a field it does not know', () => {
    expect(parsePlan({ ...full, password: 'x' })).toEqual(full);
  });

  it.each([
    ['another major version', { ...full, version: 'wrapt-setup-plan.v2' }],
    ['no version', { ...full, version: undefined }],
    ['an unknown use', { ...full, use: 'everyone' }],
    ['plugins that are not a list', { ...full, plugins: 'tasks' }],
    ['a plugin that is not text', { ...full, plugins: [1] }],
    ['an unknown place for agents', { ...full, agents: 'moon' }],
    ['an acknowledgement that is not a boolean', { ...full, foldersAcknowledged: 'yes' }],
    ['an unknown payer', { ...full, payer: 'own' }],
    ['an account without an email', { ...full, account: { name: 'M', team: '' } }],
    ['invites that are not text', { ...full, invites: [null] }],
    ['a list', [full]],
    ['nothing', null],
    ['text', 'plan'],
  ])('refuses %s', (_name, value) => {
    expect(parsePlan(value)).toBeNull();
  });
});

describe('the use', () => {
  it('puts agents in folders only for "Just me, on this computer"', () => {
    expect(withUse(blankPlan(), 'solo').agents).toBe('folders');
    expect(withUse(blankPlan(), 'always').agents).toBe('later');
    expect(withUse(blankPlan(), 'team').agents).toBe('later');
  });

  it('clears the folders acknowledgement when the use changes, and keeps it when it does not', () => {
    const solo = acknowledgeFolders(withUse(blankPlan(), 'solo'));
    expect(solo.foldersAcknowledged).toBe(true);
    expect(withUse(solo, 'solo').foldersAcknowledged).toBe(true);
    expect(withUse(solo, 'team').foldersAcknowledged).toBe(false);
    expect(withUse(withUse(solo, 'team'), 'solo').foldersAcknowledged).toBe(false);
  });

  it('never acknowledges folders that are not chosen', () => {
    expect(acknowledgeFolders(withUse(blankPlan(), 'team')).foldersAcknowledged).toBe(false);
  });

  it('forgets who pays and the invites when it is no longer a team, and keeps the account', () => {
    const always = withUse(full, 'always');
    expect(always).toMatchObject({ payer: null, payerAccepted: false, invites: [] });
    expect(always.account).toEqual(full.account);
    expect(always.plugins).toEqual(full.plugins);
  });
});

describe('what is kept for a reload', () => {
  it('round-trips the plan, the screen, the progress and the project name', () => {
    const kept: SetupProgress = {
      plan: full,
      screen: 'people',
      phase: 'asking',
      projectName: 'Main',
      pasted: ['claude', 'opencode-openai'],
    };
    expect(parseProgress(serializeProgress(kept))).toEqual(kept);
  });

  it('never holds a secret, whatever it is given', () => {
    const secrets = {
      ...blankSecrets(),
      code: 'wsetup_fictional-code',
      password: 'fictional-password-1',
      credentials: {
        claude: 'fictional-claude',
        codex: 'fictional-codex',
        'opencode-anthropic': 'fictional-anthropic',
        'opencode-openai': 'fictional-openai',
      },
    };
    // A caller that spreads too much: only the known fields may reach storage.
    const careless = {
      plan: { ...full, ...secrets },
      screen: 'setup',
      phase: 'applying',
      projectName: null,
      pasted: ['claude'],
      ...secrets,
    } satisfies SetupProgress;
    const text = serializeProgress(careless);
    for (const secret of [secrets.code, secrets.password, ...Object.values(secrets.credentials)]) {
      expect(text).not.toContain(secret);
    }
  });

  it('keeps only known accounts among those that had a login', () => {
    const text = JSON.stringify({
      plan: full,
      screen: 'ai',
      phase: 'asking',
      projectName: null,
      pasted: ['codex', 'fictional-login-text', 7],
    });
    expect(parseProgress(text)?.pasted).toEqual(['codex']);
  });

  it.each([
    ['junk', '{'],
    ['another version of the plan', JSON.stringify({ plan: { ...full, version: 'x' } })],
    ['an unknown progress', JSON.stringify({ plan: full, screen: 'ai', phase: 'paused' })],
    ['an unknown screen', JSON.stringify({ plan: full, screen: 'where', phase: 'asking' })],
    ['nothing', null],
  ])('refuses %s', (_name, text) => {
    expect(parseProgress(text)).toBeNull();
  });
});
