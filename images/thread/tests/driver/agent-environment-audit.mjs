// Root-only image test peer. Audit the running driver tree separately from the stand-in so an
// unreadable native process is a failed assertion, never an exception that cancels rotation.
import { readFile } from 'node:fs/promises';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

export async function auditAgentEnvironment({ pid, agent, read = readFile, pause = sleep, timeoutMs = 180000 }) {
  if (!Number.isSafeInteger(pid) || pid <= 0 || !['claude', 'codex', 'opencode'].includes(agent)) throw new Error('expected driver PID and agent');
  const processes = new Set(), sdk = new Set(), errors = new Map();
  let bearerPresent = false, seenDriver = false, timedOut = false;
  const deadline = Date.now() + timeoutMs;
  const native = new RegExp(`(?:^|[/\\0])${agent}(?:$|[\\0 ])|${agent}-agent-sdk/cli\\.js`);
  const visit = async (current, visited = new Set()) => {
    if (visited.has(current)) return true;
    visited.add(current);
    try {
      // Do not print environment contents or command lines, even on failure.
      const environment = await read(`/proc/${current}/environ`, 'utf8');
      if (environment.split('\0').some(line => line.startsWith('WRAPT_TOKEN='))) bearerPresent = true;
      processes.add(current);
      if (current === pid) seenDriver = true;
      const command = await read(`/proc/${current}/cmdline`, 'utf8');
      if (current !== pid && native.test(command)) sdk.add(current);
    } catch (error) {
      if (['ENOENT', 'ESRCH'].includes(error.code)) return false;
      errors.set(`${current}:${error.code}`, { pid: current, code: error.code ?? 'audit_error' });
    }
    try {
      const children = await read(`/proc/${current}/task/${current}/children`, 'utf8');
      for (const child of children.trim().split(/\s+/).filter(Boolean)) await visit(Number(child), visited);
    } catch (error) {
      if (!['ENOENT', 'ESRCH'].includes(error.code)) errors.set(`${current}:${error.code}`, { pid: current, code: error.code ?? 'audit_error' });
    }
    return true;
  };
  while (await visit(pid)) {
    if (Date.now() >= deadline) { timedOut = true; break; }
    await pause(20);
  }
  return { t: 'test.agent_environment', driver_pid: pid, processes: processes.size, sdk_processes: sdk.size,
    wrapt_bearer_present: bearerPresent, errors: [...errors.values()], timed_out: timedOut,
    ok: seenDriver && sdk.size > 0 && !bearerPresent && errors.size === 0 && !timedOut };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const report = await auditAgentEnvironment({ pid: Number(process.argv[2]), agent: process.argv[3] });
    process.stdout.write(`${JSON.stringify(report)}\n`);
    if (!report.ok) process.exitCode = 1;
  } catch { process.stderr.write('agent environment audit could not run\n'); process.exitCode = 1; }
}
