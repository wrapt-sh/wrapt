import assert from 'node:assert/strict';
import { test } from 'node:test';
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { AgentUnavailableError, CLAUDE_SDK_DIR, loadClaudeSdk, resolveClaudeSdkDir } from '../src/claude-sdk.ts';

const PACKAGE = ['node_modules', '@anthropic-ai', 'claude-agent-sdk'];

// Writes a fictional SDK package under a temporary fragment directory.
async function fakeSdk(t: { after: (fn: () => Promise<void>) => void },
  manifest: Record<string, unknown> | null, files: Record<string, string> = {}): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'wrapt-sdk-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const pkg = join(dir, ...PACKAGE);
  await mkdir(pkg, { recursive: true });
  if (manifest) await writeFile(join(pkg, 'package.json'), JSON.stringify({ name: 'fake-sdk', type: 'module', ...manifest }));
  for (const [name, body] of Object.entries(files)) await writeFile(join(pkg, name), body);
  return dir;
}

const GOOD = 'export function query() { return "fictional"; }\n';

test('the fragment directory is fixed', () => {
  assert.equal(CLAUDE_SDK_DIR, '/opt/wrapt/agent-sdk');
});

for (const [name, exportsField] of [
  ['string exports', './a.mjs'],
  ['import condition', { import: './a.mjs' }],
  ['default condition', { default: './a.mjs' }],
] as const) {
  test(`loads an SDK whose exports['.'] is ${name}`, async t => {
    const dir = await fakeSdk(t, { exports: { '.': exportsField } }, { 'a.mjs': GOOD });
    const sdk = await loadClaudeSdk(dir);
    assert.equal(typeof sdk.query, 'function');
  });
}

test('loads an SDK with only a main field', async t => {
  const dir = await fakeSdk(t, { main: './m.mjs' }, { 'm.mjs': GOOD });
  assert.equal(typeof (await loadClaudeSdk(dir)).query, 'function');
});

test('loads an SDK with a module field', async t => {
  const dir = await fakeSdk(t, { module: './m.mjs' }, { 'm.mjs': GOOD });
  assert.equal(typeof (await loadClaudeSdk(dir)).query, 'function');
});

async function unavailable(dir: string): Promise<AgentUnavailableError> {
  try { await loadClaudeSdk(dir); } catch (error) {
    assert.ok(error instanceof AgentUnavailableError);
    return error;
  }
  assert.fail('expected AgentUnavailableError');
}

test('a missing directory, package, entry or a throwing entry give AgentUnavailableError without paths', async t => {
  const empty = await mkdtemp(join(tmpdir(), 'wrapt-sdk-empty-'));
  t.after(() => rm(empty, { recursive: true, force: true }));
  const cases = [
    join(empty, 'nope'),
    empty,
    await fakeSdk(t, null),
    await fakeSdk(t, { main: './missing.mjs' }),
    await fakeSdk(t, {}),
    await fakeSdk(t, { main: './boom.mjs' }, { 'boom.mjs': 'throw new Error("secret-stack-marker");\n' }),
  ];
  for (const dir of cases) {
    const error = await unavailable(dir);
    assert.equal(error.code, 'agent_unavailable');
    assert.match(error.message, /claude/i);
    assert.match(error.message, /Anthropic/);
    assert.equal(error.message.includes(dir), false);
    assert.equal(error.message.includes('secret-stack-marker'), false);
    assert.equal(error.message.includes('at '), false);
  }
});

// The host bundle keeps the SDK beside the driver: <bundle>/agent-driver/src/claude-sdk.ts and <bundle>/agent-sdk.
test('the SDK next to the driver in a host bundle is found before the image directory', async t => {
  const bundle = await mkdtemp(join(tmpdir(), 'wrapt-bundle-'));
  t.after(() => rm(bundle, { recursive: true, force: true }));
  await mkdir(join(bundle, 'agent-sdk', ...PACKAGE), { recursive: true });
  await writeFile(join(bundle, 'agent-sdk', ...PACKAGE, 'package.json'), '{}');
  const moduleUrl = pathToFileURL(join(bundle, 'agent-driver', 'src', 'claude-sdk.ts')).href;
  assert.equal(resolveClaudeSdkDir({}, moduleUrl), join(bundle, 'agent-sdk'));
});

test('WRAPT_AGENT_SDK_DIR wins over the bundle and the image directory', async t => {
  const bundle = await mkdtemp(join(tmpdir(), 'wrapt-bundle-'));
  t.after(() => rm(bundle, { recursive: true, force: true }));
  const moduleUrl = pathToFileURL(join(bundle, 'agent-driver', 'src', 'claude-sdk.ts')).href;
  assert.equal(resolveClaudeSdkDir({ WRAPT_AGENT_SDK_DIR: '/somewhere/sdk' }, moduleUrl), '/somewhere/sdk');
});

test('without a bundle SDK or a variable the image directory is used', async t => {
  const bundle = await mkdtemp(join(tmpdir(), 'wrapt-bundle-'));
  t.after(() => rm(bundle, { recursive: true, force: true }));
  const moduleUrl = pathToFileURL(join(bundle, 'agent-driver', 'src', 'claude-sdk.ts')).href;
  assert.equal(resolveClaudeSdkDir({}, moduleUrl), CLAUDE_SDK_DIR);
});

test('a bundle SDK is loaded without an explicit directory argument', async t => {
  const bundle = await mkdtemp(join(tmpdir(), 'wrapt-bundle-'));
  t.after(() => rm(bundle, { recursive: true, force: true }));
  const pkg = join(bundle, 'agent-sdk', ...PACKAGE);
  await mkdir(pkg, { recursive: true });
  await writeFile(join(pkg, 'package.json'), JSON.stringify({ name: 'fake-sdk', type: 'module', main: './m.mjs' }));
  await writeFile(join(pkg, 'm.mjs'), GOOD);
  const moduleUrl = pathToFileURL(join(bundle, 'agent-driver', 'src', 'claude-sdk.ts')).href;
  const sdk = await loadClaudeSdk(resolveClaudeSdkDir({}, moduleUrl));
  assert.equal(typeof sdk.query, 'function');
});
