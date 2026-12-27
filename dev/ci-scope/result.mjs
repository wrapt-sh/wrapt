// The last job of ci.yml: did everything that was planned run and pass? The job itself is the check
// that a merge requires. It also writes the commit status `full-suite`, so that `main` does not
// repeat the suite for a tree that passed on its pull request.
// Node built-ins only; `verdict` is pure and the rest of the file is its input and output.
import { pathToFileURL } from 'node:url';

import { FULL } from './decide.mjs';

// Every job of ci.yml that `result` needs, and when `scope` plans it.
export const PLAN = {
  'fast-lint': { when: (s) => s.cheap },
  clippy: { when: (s) => s.cheap && s.rust },
  'web-checks': { when: (s) => s.cheap && s.web },
  'web-build': { when: (s) => s.cheap && s.web },
  rust: { when: (s) => s.full && s.rust },
  web: { when: (s) => s.full && s.web },
  e2e: { when: (s) => s.full && s.e2e },
  selfhost: { when: (s) => s.full && s.selfhost },
  thread: { when: (s) => s.full && s.thread },
};

// What `scope` has to say. An empty answer must not read as "nothing to run".
const FLAGS = ['cheap', 'full', 'rust', 'web', 'e2e', 'selfhost', 'thread'];

/**
 * `needs` is the `needs` context of the `result` job, `event` the name of the event. Returns the problems, and the state of the
 * `full-suite` status, or null when the full suite was not planned. A planned job must have
 * succeeded and any other must have been skipped, so a job that was skipped by mistake, cancelled
 * or never reported is a problem.
 */
export function verdict(needs, event) {
  if (needs.scope?.result !== 'success') return { problems: [`scope: ${needs.scope?.result ?? 'no result'}`], state: null };
  const outputs = needs.scope.outputs ?? {};
  const unclear = FLAGS.filter((f) => !['true', 'false'].includes(outputs[f]));
  if (unclear.length) return { problems: [`scope: no true or false for ${unclear.join(', ')}`], state: null };
  const scope = Object.fromEntries(FLAGS.map((f) => [f, outputs[f] === 'true']));

  const problems = [];
  if (event === 'pull_request' && !(scope.cheap && scope.full)) problems.push('scope: a pull request has to plan both tiers');
  for (const [job, { when }] of Object.entries(PLAN)) {
    const got = needs[job]?.result ?? 'no result';
    const want = when(scope) ? 'success' : 'skipped';
    if (got !== want) problems.push(`${job}: ${got}, expected ${want}`);
  }
  for (const job of Object.keys(needs)) {
    if (job !== 'scope' && !PLAN[job]) problems.push(`${job}: not in PLAN of dev/ci-scope/result.mjs`);
  }
  return { problems, state: scope.full ? (problems.length ? 'failure' : 'success') : null };
}

/** At most 140 characters. The tree's hash comes first: `passedFor` in decide.mjs reads it. */
export function describe(tree, problems) {
  const text = problems.length ? `failed: ${problems.map((p) => p.split(':')[0]).join(', ')}` : 'passed';
  return `tree:${tree} ${text}`.slice(0, 140);
}

/**
 * Writes the status on the pull request's head commit and returns a warning, or null. It never
 * fails the run: the token of a fork's pull request and of Dependabot is read-only (403), and
 * without the status `main` only repeats the suite.
 */
export async function writeStatus({ state, tree, problems, env, fetch: send = fetch }) {
  // On `main` the run itself is the result.
  if (!env.HEAD_SHA || !state) return null;
  try {
    const r = await send(`${env.GITHUB_API_URL}/repos/${env.GITHUB_REPOSITORY}/statuses/${env.HEAD_SHA}`, {
      method: 'POST',
      headers: { authorization: `Bearer ${env.GH_TOKEN}`, accept: 'application/vnd.github+json' },
      body: JSON.stringify({
        context: FULL,
        state,
        description: describe(tree, problems),
        target_url: `${env.GITHUB_SERVER_URL}/${env.GITHUB_REPOSITORY}/actions/runs/${env.GITHUB_RUN_ID}`,
      }),
      signal: AbortSignal.timeout(20_000),
    });
    return r.ok ? null : `could not write the status ${FULL} (${r.status}); main will run the suite again`;
  } catch (e) {
    return `could not write the status ${FULL} (${e.message}); main will run the suite again`;
  }
}

async function main() {
  const needs = JSON.parse(process.env.NEEDS);
  const { problems, state } = verdict(needs, process.env.GITHUB_EVENT_NAME);
  for (const [job, { result }] of Object.entries(needs)) console.log(`${job}: ${result}`);
  for (const p of problems) console.log(`::error::${p}`);
  if (problems.length) process.exitCode = 1;

  const warning = await writeStatus({ state, tree: needs.scope?.outputs?.tree, problems, env: process.env });
  if (warning) console.log(`::warning::${warning}`);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
