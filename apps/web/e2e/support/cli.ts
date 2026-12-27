import { spawn } from 'node:child_process';

export interface CliRun {
  /** Resolves with the exit code once the process ends. */
  done: Promise<number>;
  /** Everything written to stdout and stderr so far. */
  output: () => string;
  kill: () => void;
}

/**
 * Starts the `wrapt` binary named by `WRAPT_CLI_BIN`. The child never inherits
 * `WRAPT_TOKEN` or `WRAPT_URL`, so the keychain entry of the explicit `--server` origin is
 * what authenticates it (plan D20 journey 7).
 */
export function startCli(args: string[]): CliRun {
  const bin = process.env.WRAPT_CLI_BIN;
  if (bin === undefined || bin === '') throw new Error('WRAPT_CLI_BIN is not set');
  const env = { ...process.env };
  delete env.WRAPT_TOKEN;
  delete env.WRAPT_URL;
  const child = spawn(bin, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let text = '';
  child.stdout.on('data', (chunk: Buffer) => (text += chunk.toString()));
  child.stderr.on('data', (chunk: Buffer) => (text += chunk.toString()));
  const done = new Promise<number>((resolve, reject) => {
    child.on('error', reject);
    child.on('close', (code) => {
      resolve(code ?? -1);
    });
  });
  return {
    done,
    output: () => text,
    kill: () => {
      child.kill();
    },
  };
}

/** Runs the CLI to completion and returns its exit code and output. */
export async function runCli(args: string[]): Promise<{ code: number; output: string }> {
  const run = startCli(args);
  const code = await run.done;
  return { code, output: run.output() };
}

/** The server the CLI talks to: the API listener, never the web origin. */
export function apiServer(): string {
  const url = process.env.WRAPT_E2E_API_URL;
  if (url === undefined || url === '') throw new Error('WRAPT_E2E_API_URL is not set');
  return url;
}
