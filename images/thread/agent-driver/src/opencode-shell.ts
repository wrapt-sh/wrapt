import { chmodSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { basename, join } from 'node:path';

/** The key variable of each vendor whose key an AI account delivers (threadd's seat). */
export const VENDOR_KEYS: Readonly<Record<string, string>> = { anthropic: 'ANTHROPIC_API_KEY', openai: 'OPENAI_API_KEY' };

// What OpenCode's process has and no command it starts may see.
const HIDDEN = [...Object.values(VENDOR_KEYS), 'OPENCODE_SERVER_PASSWORD', 'OPENCODE_CONFIG_CONTENT', 'WRAPT_DRIVER_NONCE'];
// OpenCode goes by the shell's file name for how to call it; another shell (fish, nu) gets the default one.
const SHELLS = ['bash', 'zsh', 'sh'];

/**
 * The shell OpenCode starts every command with, its subagents' too: a script that drops the AI account's key and
 * the driver's secrets and becomes the real shell (ADR-0118: the key is in the driver's environment only). It
 * keeps a command from reading or printing the key in its environment. It is no wall: a process of the same
 * user can still read OpenCode's own environment (OS5c-2 D3). Throws when it cannot be written.
 */
export function shellWithoutKeys(env: NodeJS.ProcessEnv = process.env): string {
  const wanted = env.SHELL ?? '';
  const shell = wanted.startsWith('/') && SHELLS.includes(basename(wanted)) ? wanted
    : process.platform === 'darwin' ? '/bin/zsh' : '/bin/bash';
  const folder = join(env.HOME || homedir(), '.wrapt', 'opencode-shell');
  const path = join(folder, basename(shell));
  const script = `#!/bin/sh\n# Written by Wrapt: commands of the agent run without the AI account's key.\n` +
    `unset ${HIDDEN.join(' ')}\nexec '${shell.replaceAll("'", "'\\''")}' "$@"\n`;
  try { if (readFileSync(path, 'utf8') === script) { chmodSync(path, 0o700); return path; } } catch { /* written below */ }
  mkdirSync(folder, { recursive: true, mode: 0o700 });
  const next = `${path}.${process.pid}.new`;
  writeFileSync(next, script, { mode: 0o700 });
  renameSync(next, path);
  return path;
}
