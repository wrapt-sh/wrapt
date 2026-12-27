import { afterEach, describe, expect, it, vi } from 'vitest';
import { hasSwitcher, localSetupBridge, resetDesktopBridge, showSwitcher } from './desktop';

type Global = Window & { __TAURI__?: unknown };

function desktop(invoke: (command: string) => Promise<unknown>) {
  (window as Global).__TAURI__ = { core: { invoke } };
}

afterEach(() => {
  delete (window as Global).__TAURI__;
  resetDesktopBridge();
});

describe('hasSwitcher', () => {
  it('is false in a browser, where there is no Tauri global', async () => {
    await expect(hasSwitcher()).resolves.toBe(false);
  });

  it('is false when the app refuses desktop_info', async () => {
    desktop(() => Promise.reject(new Error('desktop_info not allowed')));
    await expect(hasSwitcher()).resolves.toBe(false);
  });

  it('is false for a desktop app from before the switcher, which answers without it', async () => {
    desktop(() => Promise.resolve({ desktop: true, version: '0.1.0' }));
    await expect(hasSwitcher()).resolves.toBe(false);
  });

  it('is true when the app answers switcher: true, and asks once per page load', async () => {
    const invoke = vi.fn(() =>
      Promise.resolve({ desktop: true, version: '0.2.0', switcher: true }),
    );
    desktop(invoke);
    await expect(hasSwitcher()).resolves.toBe(true);
    await expect(hasSwitcher()).resolves.toBe(true);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith('desktop_info');
  });
});

describe('showSwitcher', () => {
  it('asks the app to show its list of Wrapts', async () => {
    const invoke = vi.fn(() => Promise.resolve(null));
    desktop(invoke);
    await showSwitcher();
    expect(invoke).toHaveBeenCalledWith('show_switcher');
  });

  it('does nothing in a browser and swallows a refusal', async () => {
    await expect(showSwitcher()).resolves.toBeUndefined();
    desktop(() => Promise.reject(new Error('show_switcher not allowed')));
    await expect(showSwitcher()).resolves.toBeUndefined();
  });
});

describe('localSetupBridge', () => {
  type Call = [string, Record<string, unknown> | undefined];
  const fakeApp = (answers: Record<string, unknown>) => {
    const calls: Call[] = [];
    const invoke = vi.fn((command: string, args?: Record<string, unknown>) => {
      calls.push([command, args]);
      return command in answers
        ? Promise.resolve(answers[command])
        : Promise.reject(new Error(`${command} not allowed`));
    });
    desktop(invoke);
    return calls;
  };
  const claude = {
    account: 'claude',
    tool: 'claude',
    provider: 'anthropic',
    credentialType: 'claude_oauth_token',
    secret: 'sk-ant-oat01-fake',
  };
  const openaiKey = {
    account: 'opencode-openai',
    tool: 'opencode',
    provider: 'openai_api',
    credentialType: 'openai_api_key',
    // Built at runtime: a literal matched gitleaks' generic-api-key rule.
    secret: ['sk-proj', 'fictional-0001'].join('-'),
  };

  it('is null in a browser, where there is no Tauri global', () => {
    expect(localSetupBridge()).toBeNull();
  });

  it('takes the answers with take_local_setup, keeping only well-formed credentials', async () => {
    const calls = fakeApp({
      take_local_setup: {
        plugins: ['tasks', 7, 'crm'],
        worktreesAcknowledged: true,
        credentials: [
          claude,
          { ...claude, tool: 'codex' },
          { ...claude, account: 'codex' },
          { tool: 'codex', provider: 'openai', credentialType: 'codex_auth_json', secret: '' },
          { tool: 'opencode', provider: 'x', credentialType: 'y', secret: 'z' },
          openaiKey,
          // An account, its tool, provider and type must all agree (OV3b-1 D6).
          { ...openaiKey, account: 'opencode-anthropic' },
          { ...openaiKey, tool: 'codex' },
          { ...openaiKey, account: 'constructor' },
          // Without an account (an app before OV3b-1), only Claude Code and Codex count.
          { ...openaiKey, account: undefined },
          { ...claude, account: undefined, secret: 'sk-ant-oat01-older' },
        ],
      },
    });
    const answers = await localSetupBridge()?.take();
    expect(answers).toEqual({
      plugins: ['tasks', 'crm'],
      worktreesAcknowledged: true,
      credentials: [claude, openaiKey, { ...claude, secret: 'sk-ant-oat01-older' }],
    });
    expect(calls).toEqual([['take_local_setup', undefined]]);
  });

  it('reads anything but true as no acknowledgement', async () => {
    fakeApp({ take_local_setup: { plugins: [], worktreesAcknowledged: 'yes', credentials: [] } });
    await expect(localSetupBridge()?.take()).resolves.toMatchObject({
      worktreesAcknowledged: false,
    });
  });

  it('takes null when the app answers null, refuses, or answers something else', async () => {
    fakeApp({ take_local_setup: null });
    await expect(localSetupBridge()?.take()).resolves.toBeNull();
    fakeApp({});
    await expect(localSetupBridge()?.take()).resolves.toBeNull();
    fakeApp({ take_local_setup: 'answers' });
    await expect(localSetupBridge()?.take()).resolves.toBeNull();
  });

  it('reports a step with its state, and the reason only when it failed', async () => {
    const calls = fakeApp({ local_setup_step: null });
    const bridge = localSetupBridge();
    await bridge?.step('account', 'running');
    await bridge?.step('ai:codex', 'failed', 'The provider did not accept that credential.');
    expect(calls).toEqual([
      ['local_setup_step', { step: 'account', state: 'running' }],
      [
        'local_setup_step',
        {
          step: 'ai:codex',
          state: 'failed',
          reason: 'The provider did not accept that credential.',
        },
      ],
    ]);
  });

  it('swallows a refused report', async () => {
    fakeApp({});
    await expect(localSetupBridge()?.step('finish', 'done')).resolves.toBeUndefined();
  });

  it.each<[unknown, string]>([
    ['retry', 'retry'],
    ['skip', 'skip'],
    ['none', 'none'],
    [null, 'none'],
    ['later', 'none'],
  ])('reads the decision %j as %s', async (answer, decision) => {
    fakeApp({ local_setup_decision: answer });
    await expect(localSetupBridge()?.decision()).resolves.toBe(decision);
  });

  it('reads a refused decision as none', async () => {
    fakeApp({});
    await expect(localSetupBridge()?.decision()).resolves.toBe('none');
  });

  it('says it is done with local_setup_done', async () => {
    const calls = fakeApp({ local_setup_done: null });
    await localSetupBridge()?.done();
    expect(calls).toEqual([['local_setup_done', undefined]]);
  });
});
