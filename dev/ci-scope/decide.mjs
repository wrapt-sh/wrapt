// The first job of ci.yml: what this run has to do.
// Node built-ins only; `decide` is pure and the rest of the file is its input and output.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { everything, needsRelease, scopeOf } from './scope.mjs';

export const FULL = 'full-suite';
// Only this workflow's token writes the status; one by anybody else is not evidence.
const AUTHOR = 'github-actions[bot]';

const nothing = () => ({ rust: false, web: false, selfhost: false, quick: false, thread: false, e2e: false });
const any = (scope) => Object.values(scope).some(Boolean);
// The journeys drive the web app against the real server, so either side can break them.
const journeys = (scope) => ({ e2e: scope.rust || scope.web });

// The self-host check boots a debug build, unless the files are unknown or the release build depends on them.
const quick = (selfhost, files) => ({ quick: Boolean(selfhost && files) && !needsRelease(files) });

/** The newest status of `context`. GitHub lists statuses newest first. */
const latest = (statuses, context) => statuses.find((s) => s.context === context);

/** Whether `context` passed for exactly this tree. */
export function passedFor(statuses, context, tree) {
  const s = latest(statuses, context);
  return Boolean(tree) && s?.state === 'success' && s.creator?.login === AUTHOR && s.description?.split(' ')[0] === `tree:${tree}`;
}

/**
 * `{ cheap, full, rust, web, selfhost, quick, thread, e2e, reused, reason }`
 * - `cheap`, `full`: which tiers run; the suites say what they run for;
 * - `quick`: the self-host check boots a debug build instead of the release build;
 * - `reused`: `main` has the tree that already passed on its pull request.
 *
 * `statuses` are those of the head commit of the pull request that was merged. `null` means they
 * could not be read, which never skips anything. A pull request from a fork has none, because its
 * token is read-only, so `main` runs everything again after it.
 */
export function decide({ event, files, tree, statuses }) {
  const run = (o) => ({ cheap: false, full: false, ...nothing(), reused: false, ...o });

  if (event === 'pull_request') {
    const scope = files ? scopeOf(files) : everything();
    return run({
      ...scope,
      ...journeys(scope),
      ...quick(scope.selfhost, files),
      cheap: true,
      full: true,
      reason: any(scope) ? 'pull request: everything it can affect' : 'pull request; no suite is affected',
    });
  }

  if (event === 'push') {
    // The thread image workflow has its own trigger on main. So has the self-host check for a change
    // that needs the release build, which is what fills its Docker layer cache.
    const selfhost = !files || (scopeOf(files).selfhost && !needsRelease(files));
    const all = { ...everything(), e2e: true, selfhost, ...quick(selfhost, files), thread: false };
    if (!passedFor(statuses ?? [], FULL, tree)) return run({ ...all, cheap: true, full: true, reason: 'this tree has not passed the full suite' });
    // Pull requests read the sccache entries of main, so after a change of dependencies the two lint
    // jobs that use sccache run here too. rust-deps.yml packs the crates for the build jobs.
    if (!files || files.some((f) => ['Cargo.lock', 'rust-toolchain.toml'].includes(f))) {
      return run({ cheap: true, rust: true, reason: 'the tree passed on the pull request; the lint jobs run to fill their cache' });
    }
    return run({ reused: true, reason: 'the identical tree passed the full suite on its pull request' });
  }

  // A merge queue, or a run by hand. By hand, the self-host and thread image workflows are started
  // on their own.
  const own = event === 'workflow_dispatch' ? { selfhost: false, quick: false, thread: false } : {};
  return run({ ...everything(), e2e: true, ...quick(true, files), ...own, cheap: true, full: true, reason: `${event}: everything` });
}

/** The hash of a tree. `entries` is the output of `git ls-tree -r HEAD`. */
export function treeHash(entries) {
  return createHash('sha256').update(entries).digest('hex').slice(0, 40);
}

function git(...args) {
  const r = spawnSync('git', args, { encoding: 'utf8', maxBuffer: 1 << 28 });
  if (r.status !== 0) throw new Error(`git ${args[0]}: ${r.stderr}`);
  return r.stdout;
}

async function api(path) {
  const { GITHUB_API_URL, GITHUB_REPOSITORY, GH_TOKEN } = process.env;
  const r = await fetch(`${GITHUB_API_URL}/repos/${GITHUB_REPOSITORY}/${path}`, {
    headers: { authorization: `Bearer ${GH_TOKEN}`, accept: 'application/vnd.github+json' },
    signal: AbortSignal.timeout(20_000),
  });
  if (!r.ok) throw new Error(`GET ${path}: ${r.status}`);
  return r.json();
}

/** Runs `f`; an error is a warning and `null`, which makes `decide` run more, never less. */
async function orNull(what, f) {
  try {
    return await f();
  } catch (e) {
    console.log(`::warning::${what}: ${e.message}`);
    return null;
  }
}

/** The head commit of the pull request that `main` has just merged, if there is one. */
async function mergedHead() {
  const pulls = await api(`commits/${process.env.GITHUB_SHA}/pulls`);
  return pulls.find((p) => p.merged_at && p.merge_commit_sha === process.env.GITHUB_SHA)?.head.sha ?? null;
}

async function main() {
  const event = process.env.GITHUB_EVENT_NAME;
  const tree = await orNull('the tree hash', () => treeHash(git('ls-tree', '-r', 'HEAD')));
  // HEAD is the merge commit of a pull request, or the squashed commit on main; its first parent
  // is what the change goes on top of. `--no-renames` lists both names of a moved file.
  const files = await orNull('the changed files', () => git('diff', '--name-only', '--no-renames', '-z', 'HEAD^1', 'HEAD').split('\0').filter(Boolean));
  const head = event === 'push' ? await orNull('the pull request of this commit', mergedHead) : null;
  const statuses = head && (await orNull('the statuses', () => api(`commits/${head}/statuses?per_page=100`)));

  const { reason, ...flags } = decide({ event, files, tree, statuses });
  const out = { ...flags, tree: tree ?? '' };
  appendFileSync(process.env.GITHUB_OUTPUT, Object.entries(out).map(([k, v]) => `${k}=${v}\n`).join(''));
  const line = `${reason}. ${Object.entries(flags).filter(([, v]) => v).map(([k]) => k).join(', ') || 'nothing to run'}`;
  console.log(line);
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, `**Scope:** ${line}\n`);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
