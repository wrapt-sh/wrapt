// One turn of each agent SDK against the mock, with the image's system binaries (plan D9, G4 u-42).
//   node sdk-turns.mjs claude|codex            env: MOCK_URL (required), SDK_DIR (the Codex SDK's node_modules dir),
//                                              CLAUDE_SDK_DIR (the Claude SDK's node_modules dir, OS7d-3b)
// Prints one JSON line with what happened; exits non-zero on any failure.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';

const root = process.env.SDK_DIR ?? '/opt/wrapt/agent-driver/node_modules';
// The Claude Agent SDK is installed by the anthropic fragment in its own directory.
const claudeRoot = process.env.CLAUDE_SDK_DIR ?? '/opt/wrapt/agent-sdk/node_modules';
const mock = process.env.MOCK_URL;
const which = process.argv[2];
const workdir = process.env.WORKDIR ?? '/data/workspace';
if (!mock) throw new Error('MOCK_URL is required');
const claudeBin = process.env.CLAUDE_BIN ?? '/usr/local/bin/claude';
const codexBin = process.env.CODEX_BIN ?? '/usr/local/bin/codex';
const version = (bin) => execFileSync(bin, ['--version'], { encoding: 'utf8' }).trim();
const sdkVersion = (pkg, dir = root) => JSON.parse(fs.readFileSync(`${dir}/${pkg}/package.json`, 'utf8')).version;

if (which === 'claude') {
  const { query } = await import(`${claudeRoot}/@anthropic-ai/claude-agent-sdk/sdk.mjs`);
  const events = [];
  for await (const m of query({
    prompt: '[[scenario:sdk-claude]] Write the proof file and report.',
    options: {
      pathToClaudeCodeExecutable: claudeBin,
      permissionMode: 'bypassPermissions',
      allowDangerouslySkipPermissions: true,
      cwd: workdir,
      env: { ...process.env, ANTHROPIC_BASE_URL: mock },
    },
  })) events.push(m);
  const init = events.find((e) => e.type === 'system' && e.subtype === 'init');
  const result = events.find((e) => e.type === 'result');
  const tools = events
    .filter((e) => e.type === 'assistant')
    .flatMap((e) => e.message.content.filter((c) => c.type === 'tool_use').map((c) => c.name));
  const out = {
    sdk: 'claude',
    sdk_version: sdkVersion('@anthropic-ai/claude-agent-sdk', claudeRoot),
    system_binary: claudeBin,
    system_version: version(claudeBin),
    init_claude_code_version: init?.claude_code_version,
    permission_mode: init?.permissionMode,
    tools_used: tools,
    result_subtype: result?.subtype,
    is_error: result?.is_error,
    result: result?.result,
  };
  console.log(JSON.stringify(out));
  if (result?.subtype !== 'success' || result?.is_error) process.exit(1);
} else if (which === 'codex') {
  const { Codex } = await import(`${root}/@openai/codex-sdk/dist/index.js`);
  const codex = new Codex({
    codexPathOverride: codexBin,
    env: { ...process.env, MOCK_LLM_KEY: 'fictional-mock-key-AG1-TEST' },
    config: {
      model_provider: 'mock',
      model_providers: { mock: { name: 'mock', base_url: `${mock}/v1`, wire_api: 'responses', env_key: 'MOCK_LLM_KEY' } },
    },
  });
  const thread = codex.startThread({ model: 'gpt-mock', skipGitRepoCheck: true, workingDirectory: workdir });
  const turn = await thread.run('[[scenario:sdk-codex]] Write the proof file and report.');
  const out = {
    sdk: 'codex',
    sdk_version: sdkVersion('@openai/codex-sdk'),
    system_binary: codexBin,
    system_version: version(codexBin),
    items: turn.items.map((i) => i.type),
    commands: turn.items.filter((i) => i.type === 'command_execution').map((i) => i.exit_code),
    final_response: turn.finalResponse,
  };
  console.log(JSON.stringify(out));
  if (!turn.finalResponse?.startsWith('sdk-codex finished')) process.exit(1);
} else {
  throw new Error('usage: sdk-turns.mjs claude|codex');
}
