import { describe, expect, it } from 'vitest';
import { readPaste } from './credentials';

// Built at runtime: literals of these shapes match gitleaks' rules.
const key = (prefix: string, length = 40) => `${prefix}-${'fictional0'.repeat(6).slice(0, length)}`;
const CLAUDE = key('sk-ant-oat01');
const ANTHROPIC = key('sk-ant-api03');
const OPENAI = key(['sk', 'proj'].join('-'));
const CODEX = JSON.stringify({
  auth_mode: 'chatgpt',
  OPENAI_API_KEY: null,
  tokens: { access_token: 'fictional-access', refresh_token: 'fictional-refresh' },
});

describe('readPaste: which account a paste is', () => {
  it('takes what each card asks for', () => {
    expect(readPaste('claude', CLAUDE)).toEqual({ account: 'claude', secret: CLAUDE });
    expect(readPaste('codex', CODEX)).toEqual({ account: 'codex', secret: CODEX });
    expect(readPaste('opencode', ANTHROPIC)).toEqual({
      account: 'opencode-anthropic',
      secret: ANTHROPIC,
    });
    expect(readPaste('opencode', OPENAI)).toEqual({ account: 'opencode-openai', secret: OPENAI });
  });

  it('drops the spaces and the line break around a paste, and a break a terminal put inside', () => {
    expect(readPaste('claude', `  ${CLAUDE}\n`)).toEqual({ account: 'claude', secret: CLAUDE });
    const wrapped = `${CLAUDE.slice(0, 30)}\n${CLAUDE.slice(30)}`;
    expect(readPaste('claude', wrapped)).toEqual({ account: 'claude', secret: CLAUDE });
  });

  it("takes Claude Code's credentials file, as the server does", () => {
    const file = JSON.stringify({ claudeAiOauth: { accessToken: CLAUDE } });
    expect(readPaste('claude', file)).toEqual({ account: 'claude', secret: file });
  });

  it('takes a Codex login with an API key in it', () => {
    const file = JSON.stringify({ OPENAI_API_KEY: OPENAI });
    expect(readPaste('codex', file)).toEqual({ account: 'codex', secret: file });
  });

  it.each([
    ['claude', ANTHROPIC, 'This is an Anthropic API key. Paste it under OpenCode.'],
    ['claude', OPENAI, 'This is an OpenAI API key. Paste it under OpenCode.'],
    ['claude', CODEX, 'This is a Codex login. Paste it under Codex.'],
    ['codex', CLAUDE, 'This is a Claude Code token. Paste it under Claude Code.'],
    ['codex', OPENAI, 'This is an OpenAI API key. Paste it under OpenCode.'],
    ['opencode', CLAUDE, 'This is a Claude Code token. Paste it under Claude Code.'],
    ['opencode', CODEX, 'This is a Codex login. Paste it under Codex.'],
  ] as const)('%s: names the right card for another kind of login', (card, text, problem) => {
    expect(readPaste(card, text)).toEqual({ problem });
  });

  it.each([
    ['claude', '', 'Paste the token first.'],
    ['codex', '  ', 'Paste the login first.'],
    ['opencode', '', 'Paste a key first.'],
    ['claude', 'hello', 'Paste the whole token that claude setup-token prints.'],
    ['claude', '{"claudeAiOauth":{}}', 'Paste the whole token that claude setup-token prints.'],
    ['codex', '{"tokens":{', 'Paste the whole login, from the first { to the last }.'],
    ['codex', '{"tokens":{}}', 'Paste the whole login, from the first { to the last }.'],
    ['codex', 'hello', 'Paste the whole login, from the first { to the last }.'],
    ['opencode', 'sk-short', 'Paste the whole API key: 20 to 400 characters with no spaces.'],
    ['opencode', 'hello', 'An Anthropic key starts with sk-ant-, an OpenAI key with sk-.'],
  ] as const)('%s: %j is not one', (card, text, problem) => {
    expect(readPaste(card, text)).toEqual({ problem });
  });

  it('never repeats the paste in a problem', () => {
    for (const card of ['claude', 'codex', 'opencode'] as const) {
      for (const text of [CLAUDE, ANTHROPIC, OPENAI, CODEX, 'fictional-junk']) {
        const read = readPaste(card, text);
        if ('problem' in read) expect(read.problem).not.toContain(text);
      }
    }
  });
});
