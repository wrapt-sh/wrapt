import assert from 'node:assert/strict';
import { test } from 'node:test';

const ready = async (text, agent = 'claude') => {
  const { composerReady } = await import('./composer-ready.mjs');
  return composerReady(text, agent);
};
test('Claude NBSP composer from CI run 2 is ready, below rendered history', async () => {
  assert.equal(await ready('❯ [[scenario:switch-claude]] remember the code word\n● codeword-fictional\n\n─────\n❯\u00a0\n─────\n  ⏵⏵ auto mode on (shift+tab to cycle)'), true);
});
test('boxed composers accept arbitrary placeholder text for either agent', async () => {
  for (const prompt of ['│ > ', '│ ❯ Choose something to build │', '❯\u00a0', '> ', '┃ ❯ Describe your next task ┃']) {
    assert.equal(await ready(`● Previous answer\n┌────────┐\n${prompt}\n└────────┘\n? for shortcuts`), true, prompt);
  }
  assert.equal(await ready('• Previous answer\n╭──────╮\n│ › Fix a bug │\n╰──────╯\n100% context left · ? for shortcuts', 'codex'), true);
});
test('history prompts and a composer above the last rendered content are never ready', async () => {
  for (const pane of [
    '❯ [[scenario:switch-claude]] remember the code word\n● codeword-fictional',
    '❯ [[scenario:switch-claude]] remember the code word\n──────\n',
    '│ ❯ [[scenario:switch-claude]] remember │\n● working',
    '❯ Ask anything\n● Later rendered content',
    'Claude Code\nConnecting MCP servers…', '',
  ]) assert.equal(await ready(pane), false, pane);
});

test('Codex run-3 model footer below the idle composer is status, not transcript', async () => {
  const pane = '› [[scenario:switch-codex]] what is the code word\n\n• codeword-fictional\n' +
    '• Worked for <1s • 14:57\n\n› Ask Codex to do anything\n\n' +
    '  Fictional contract-test model low · /data/workspace\n  ? for shortcuts';
  assert.equal(await ready(pane, 'codex'), true);
  assert.equal(await ready(pane.replace('› Ask Codex to do anything', '• Still working'), 'codex'), false);
  assert.equal(await ready(pane.replace('Fictional contract-test model low · /data/workspace', '• Later rendered content'), 'codex'), false);
});

// Image CI run 40282994668: Codex 0.163.0 draws a provisional startup composer while
// `codex resume` is still loading. Keys typed there straddled the hand-off to the session view
// ("?" and Enter were lost), so it must never count as the console composer.
test('Codex provisional startup composer (resuming or forking) is not ready', async () => {
  const startup = '  >_ OpenAI Codex (v0.163.0)\n     /data/workspace\n\n  Resuming session…\n\n' +
    '› Ask Codex to do anything\n\n  ? for shortcuts';
  assert.equal(await ready(startup, 'codex'), false);
  assert.equal(await ready(startup.replace('Resuming', 'Forking'), 'codex'), false);
  const resumed = '  >_ OpenAI Codex (v0.163.0)\n     /data/workspace\n  permissions: YOLO mode\n\n' +
    '› [[scenario:switch-codex]] remember the code word codeword-fictional\n\n• codeword-fictional\n\n' +
    '  Worked for <1s • 07:48\n\n› Ask Codex to do anything\n\n' +
    '  Fictional contract-test model low · /data/workspace\n  ? for shortcuts';
  assert.equal(await ready(resumed, 'codex'), true);
});
