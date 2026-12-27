import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

// The Anthropic agent fragment installs the SDK here (ADR-0051); the base image has none.
export const CLAUDE_SDK_DIR = '/opt/wrapt/agent-sdk';
const PACKAGE_DIR = ['node_modules', '@anthropic-ai', 'claude-agent-sdk'];

export type ClaudeSdk = typeof import('@anthropic-ai/claude-agent-sdk');

// The message is fixed per agent: it never carries a path, an import error or a stack.
export class AgentUnavailableError extends Error {
  readonly code = 'agent_unavailable';
  constructor(message = 'claude is not installed in this image (the Anthropic agent fragment is missing)') {
    super(message);
    this.name = 'AgentUnavailableError';
  }
}

// Picks a string target from an exports value: a string, or nested import then default conditions.
function target(value: unknown): string | undefined {
  if (typeof value === 'string') return value;
  if (value && typeof value === 'object') {
    const conditions = value as Record<string, unknown>;
    return target(conditions.import) ?? target(conditions.default);
  }
  return undefined;
}

// Where the SDK lives, first match wins: $WRAPT_AGENT_SDK_DIR; `agent-sdk/` beside the driver in a host
// toolchain bundle (<bundle>/agent-driver/src/claude-sdk.ts, <bundle>/agent-sdk); the image directory.
export function resolveClaudeSdkDir(
  env: Record<string, string | undefined> = process.env,
  moduleUrl: string = import.meta.url,
): string {
  const configured = env.WRAPT_AGENT_SDK_DIR;
  if (configured) return configured;
  const bundled = join(dirname(fileURLToPath(moduleUrl)), '..', '..', 'agent-sdk');
  if (existsSync(join(bundled, ...PACKAGE_DIR, 'package.json'))) return bundled;
  return CLAUDE_SDK_DIR;
}

export async function loadClaudeSdk(dir: string = resolveClaudeSdkDir()): Promise<ClaudeSdk> {
  try {
    const packageDir = join(dir, ...PACKAGE_DIR);
    const manifest = JSON.parse(await readFile(join(packageDir, 'package.json'), 'utf8')) as
      { exports?: Record<string, unknown> | string; module?: unknown; main?: unknown };
    const exported = typeof manifest.exports === 'object' && manifest.exports ? manifest.exports['.'] : manifest.exports;
    const entry = target(exported) ?? target(manifest.module) ?? target(manifest.main);
    if (!entry) throw new Error('no entry');
    return await import(pathToFileURL(join(packageDir, entry)).href) as ClaudeSdk;
  } catch {
    throw new AgentUnavailableError();
  }
}
