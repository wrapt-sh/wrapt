import { describe, expect, it } from 'vitest';
import {
  canChooseSolo,
  nextScreen,
  previousScreen,
  setupFlow,
  type FlowContext,
  screenAfterReload,
} from './flow';
import { blankPlan, withUse, type ScreenId, type Use } from './plan';

/** `wrapt server up` on a laptop: the server proved that the request comes from its computer. */
const laptop: FlowContext = { local: true, loopback: true, code: false, resumed: null };
/** A new server's own page, opened without its setup link. */
const server: FlowContext = { local: false, loopback: false, code: true, resumed: null };

const flow = (use: Use | null, context: FlowContext) =>
  setupFlow('new', use === null ? blankPlan() : withUse(blankPlan(), use), context);

describe('setupFlow: a new Wrapt (plan D3)', () => {
  it('on this computer, just me', () => {
    expect(flow('solo', laptop)).toEqual([
      ...['start', 'use', 'plugins', 'ai'],
      ...['setup', 'project', 'done'],
    ]);
  });

  it.each(['always', 'team'] as const)('on this computer, %s: only "set it up there"', (use) => {
    expect(flow(use, laptop)).toEqual(['start', 'use', 'elsewhere']);
  });

  it('on a server, always on', () => {
    expect(flow('always', server)).toEqual([
      ...['start', 'code', 'use', 'plugins', 'ai', 'account', 'review'],
      ...['setup', 'project', 'done'],
    ]);
  });

  it('on a server, a team', () => {
    expect(flow('team', server)).toEqual([
      ...['start', 'code', 'use', 'plugins', 'ai', 'account', 'people', 'review'],
      ...['setup', 'project', 'done'],
    ]);
  });

  it('asks for the code only when the visitor is not let in', () => {
    expect(flow('team', { ...server, code: false })).not.toContain('code');
  });

  it('joining is one screen', () => {
    expect(setupFlow('join', blankPlan(), server)).toEqual(['start', 'join']);
  });

  it('a server seen from its own console is still a server', () => {
    const console = { ...server, local: true, code: false };
    expect(flow('team', console)).toContain('account');
    expect(flow('team', console)).not.toContain('elsewhere');
  });

  it('a forwarded port is a server: there is a way on for every use', () => {
    const tunnel = { ...server, loopback: true };
    expect(flow('always', tunnel)).toContain('account');
    expect(canChooseSolo(tunnel)).toBe(false);
  });

  it('offers "Just me, on this computer" only on this computer', () => {
    expect(canChooseSolo(laptop)).toBe(true);
    expect(canChooseSolo(server)).toBe(false);
  });

  it('has no screen for where Wrapt runs, where agents work or email', () => {
    for (const use of ['solo', 'always', 'team', null] as const) {
      for (const context of [laptop, server]) {
        const ids: string[] = flow(use, context);
        for (const gone of ['where', 'agents', 'mail', 'runner']) expect(ids).not.toContain(gone);
      }
    }
  });
});

describe('setupFlow: a signed-in admin whose setup was interrupted', () => {
  const resumed = (use: Use | null, foldersOn = false, local = true): FlowContext => ({
    local,
    loopback: local,
    code: false,
    resumed: { use, foldersOn },
  });

  it('on this computer: the folders screen first, because nobody acknowledged them here', () => {
    expect(flow('solo', resumed('solo'))).toEqual([
      ...['agents', 'plugins', 'ai', 'setup', 'project', 'done'],
    ]);
  });

  it('not when folders already run', () => {
    expect(flow('solo', resumed('solo', true))[0]).toBe('plugins');
  });

  it('a team: from plugins on, without code, use and account', () => {
    expect(flow('team', resumed('team', false, false))).toEqual([
      ...['plugins', 'ai', 'people', 'review', 'setup', 'project', 'done'],
    ]);
  });

  it('always on: the same without people', () => {
    expect(flow('always', resumed('always', false, false))).toEqual([
      ...['plugins', 'ai', 'review', 'setup', 'project', 'done'],
    ]);
  });

  it('a team on a loopback Wrapt goes on: its account exists already', () => {
    expect(flow('team', resumed('team'))).not.toContain('elsewhere');
  });

  it('asks the use when no preset is recorded; then the card acknowledges the folders', () => {
    expect(flow('solo', resumed(null))).toEqual([
      ...['use', 'plugins', 'ai', 'setup', 'project', 'done'],
    ]);
    expect(flow(null, resumed(null, false, false))[0]).toBe('use');
  });
});

describe('Back and Continue', () => {
  const ids = flow('solo', laptop);
  it('move by one and stop at the ends', () => {
    expect(nextScreen(ids, 'use')).toBe('plugins');
    expect(previousScreen(ids, 'plugins')).toBe('use');
    expect(previousScreen(ids, 'start')).toBeNull();
    expect(nextScreen(ids, 'done')).toBeNull();
  });

  it('never go back into the questions once setup has run', () => {
    expect(previousScreen(ids, 'setup')).toBeNull();
    expect(previousScreen(ids, 'project')).toBeNull();
    expect(previousScreen(ids, 'done')).toBeNull();
  });
});

describe('a reloaded page', () => {
  const server: FlowContext = { local: false, loopback: false, code: false, resumed: null };
  const plan = {
    ...withUse(blankPlan(), 'team'),
    account: {
      name: 'Maya Lind',
      email: 'maya.lind@wrapt.example',
      team: 'Example Co',
      viaProvider: false,
    },
  };
  const after = (
    screen: ScreenId,
    over: Partial<Parameters<typeof screenAfterReload>[1]> = {},
    context: FlowContext = server,
  ) => screenAfterReload(setupFlow('new', plan, context), { screen, plan, pasted: [], ...over });

  it('stays where it was before any secret was typed', () => {
    expect(after('plugins')).toBe('plugins');
    expect(after('ai')).toBe('ai');
  });

  it('goes back to the first secret it lost: the code, a login, the password', () => {
    expect(after('review', {}, { ...server, code: true })).toBe('code');
    expect(after('review', { pasted: ['claude'] })).toBe('ai');
    expect(after('review')).toBe('account');
  });

  it('asks for no password of an account that signs in with a provider', () => {
    const account = { ...plan.account, viaProvider: true };
    expect(after('review', { plan: { ...plan, account } })).toBe('review');
  });

  it('goes from the list, or past it, back to the last question', () => {
    const resumed: FlowContext = { ...server, resumed: { use: 'team', foldersOn: false } };
    expect(after('setup', {}, resumed)).toBe('review');
    expect(after('project', {}, resumed)).toBe('review');
  });

  it('starts over on a screen this path does not have', () => {
    expect(after('agents')).toBe('start');
  });
});
