import type {
  ApprovalView,
  BucketProvider,
  CredentialType,
  Effort,
  ModelOption,
  EntityChip,
  GitFileStatus,
  PrChecks,
  PrStatus,
  WraptView,
  PoolBucket,
  ProjectRepo,
  RunnerOption,
  RunnerRef,
  SandboxSize,
  Thread,
  ThreadAgent,
  ThreadEventKind,
  ThreadEventV1,
  ThreadStatus,
} from '@wrapt/api-client/platform';
import { MOCK_USERS } from './fixtures';

/** A legacy Threads project as the mock keeps it (the alias that served it is gone, PJ8e). */
export interface Project {
  archived_at?: string | null;
  description: string;
  id: string;
  include_builtins?: boolean;
  name: string;
  open_threads: number;
  repos: ProjectRepo[];
  skills?: string[];
  slug?: string | null;
  version: number;
}

/**
 * Fictional Threads data for the mock API (AG6b D15): the mockup's threads TH-1 to TH-5 and
 * accounts (`mockup/data.js`), converted to the contract shapes and the v1 chat events, plus a
 * waiting-for-approval, a failed, a provisioning, a queued and a suspended thread. The people are
 * the mock sign-in users; the mockup's owners map `mo` to Maya, `nf` and `sr` to Tom, `dp` to
 * Ines and `tb` to Maya. Every address is invented.
 */

const user = (index: number): string => MOCK_USERS[index]?.user.id ?? '';
export const MAYA = user(0);
export const TOM = user(1);
export const GWEN = user(2);
export const INES = user(3);

/** The fixture "now": created and updated times are before it, so the order never depends on the clock. */
export const THREADS_BASE_TIME = Date.UTC(2026, 9, 25, 14, 0, 0);
const MIN = 60_000;
const at = (minutesBefore: number): string =>
  new Date(THREADS_BASE_TIME - minutesBefore * MIN).toISOString();

export const uuid = (block: string, n: number): string =>
  `0198f0c0-${block}-7000-8000-${String(n).padStart(12, '0')}`;

// ---------------------------------------------------------------------------------------------
// Steps, sizes
// ---------------------------------------------------------------------------------------------

export const SIZE_LABELS: Record<SandboxSize, string> = {
  '2x8': '2 vCPU · 8 GB',
  '4x16': '4 vCPU · 16 GB',
  '8x32': '8 vCPU · 32 GB',
  '16x64': '16 vCPU · 64 GB',
};

export const REPOS = ['acme-app', 'acme-cli', 'acme-website', 'acme-crm', 'harness', 'acme-promo'];

export const STEP_DEFS = [
  ['reserve_capacity', 'Reserving capacity'],
  ['start_vm', 'Starting VM'],
  ['attach_workspace', 'Attaching workspace'],
  ['fetch_repos', 'Fetching repos'],
  ['run_repo_setup', 'Running repo setup'],
  ['start_agent', 'Starting agent'],
  ['connect_company_data', 'Connecting company data'],
] as const;

export const IMAGE = 'wrapt-2026.10.18';

// ---------------------------------------------------------------------------------------------
// The v1 events
// ---------------------------------------------------------------------------------------------

type DataOf<K extends ThreadEventKind> = Extract<ThreadEventV1, { kind: K }>['data'];

/** One scripted event before it gets its `seq`, `at` and thread key. */
export interface ScriptedEvent {
  kind: ThreadEventKind;
  data: unknown;
  origin: ThreadEventV1['origin'];
  turn?: string;
  /** Minutes after the thread started. */
  atMin: number;
  /** The tool-use id of the subagent that produced it (TC7); absent for the main agent. */
  parent?: string;
}

/** A tiny builder so the fixtures below read like the mockup's `msgs`. */
export class Script {
  readonly events: ScriptedEvent[] = [];
  private turn = 0;
  private clock = 0;
  private parent: string | undefined;
  private from: ThreadEventV1['origin'] = 'chat';

  /** Moves the script clock to `minutes` after the start. */
  at(minutes: number): this {
    this.clock = minutes;
    return this;
  }

  private push<K extends ThreadEventKind>(
    kind: K,
    data: DataOf<K>,
    origin: ThreadEventV1['origin'] = this.from,
    turn: string | undefined = this.turn > 0 ? `turn-${String(this.turn)}` : undefined,
  ): this {
    this.clock += 0.2;
    this.events.push({
      kind,
      data,
      origin,
      ...(turn === undefined ? {} : { turn }),
      atMin: this.clock,
      ...(this.parent === undefined ? {} : { parent: this.parent }),
    });
    return this;
  }

  /**
   * A subagent of the main agent (TC7): its own `tool.started` (family `subagent`), what it did
   * inside (events with `parent` = `id`), and, unless it still runs, its `tool.completed` with the
   * report as `output`, `seconds` after the start.
   */
  subagent(
    id: string,
    input: { subagent_type: string; description: string; prompt: string },
    inside: (s: this) => void,
    done: 'running' | { output: string; seconds: number; status?: 'ok' | 'error' },
  ): this {
    this.push('tool.started', { call_id: id, family: 'subagent', name: 'Agent', input });
    const startedAt = this.clock;
    this.parent = id;
    inside(this);
    this.parent = undefined;
    if (done !== 'running') {
      this.clock = Math.max(this.clock, startedAt + done.seconds / 60 - 0.2);
      this.push('tool.completed', {
        call_id: id,
        status: done.status ?? 'ok',
        summary: 'Report',
        output: done.output,
      });
      // The completed event lands exactly `seconds` after the start.
      const last = this.events.at(-1);
      if (last) last.atMin = startedAt + done.seconds / 60;
    }
    return this;
  }

  /** What was typed and done in the terminal: the history says "in console". */
  inConsole(inside: (s: this) => void): this {
    this.from = 'console';
    inside(this);
    this.from = 'chat';
    return this;
  }

  user(text: string, by: string, minutes?: number): this {
    if (minutes !== undefined) this.clock = minutes;
    return this.push('message.user', { text, by });
  }

  startTurn(by?: string): this {
    this.turn += 1;
    return this.push('turn.started', by === undefined ? {} : { by });
  }

  endTurn(status: 'done' | 'interrupted' | 'failed' = 'done', error?: string): this {
    return this.push('turn.completed', error === undefined ? { status } : { status, error });
  }

  agent(text: string, id: string, minutes?: number): this {
    if (minutes !== undefined) this.clock = minutes;
    return this.push('message.agent', { msg_id: id, text });
  }

  reasoning(summary: string): this {
    return this.push('reasoning', { summary });
  }

  /** `tool.started` and, unless `running`, `tool.completed`. */
  tool(
    id: string,
    family: DataOf<'tool.started'>['family'],
    name: string,
    input: unknown,
    done:
      | 'running'
      | {
          summary: string;
          output?: string;
          output_ref?: string;
          status?: 'ok' | 'error' | 'denied';
          exit_code?: number;
        },
    module?: string,
  ): this {
    this.push('tool.started', {
      call_id: id,
      family,
      name,
      ...(module === undefined ? {} : { module }),
      ...(family === 'mcp' ? { server: 'harness' } : {}),
      input,
    });
    if (done !== 'running')
      this.push('tool.completed', {
        call_id: id,
        status: done.status ?? 'ok',
        summary: done.summary,
        ...(done.exit_code === undefined ? {} : { exit_code: done.exit_code }),
        ...(done.output === undefined ? {} : { output: done.output }),
        ...(done.output_ref === undefined ? {} : { output_ref: done.output_ref }),
      });
    return this;
  }

  file(
    path: string,
    change: DataOf<'file.changed'>['change'],
    additions: number,
    deletions: number,
    diff?: string,
    diffRef?: string,
  ): this {
    return this.push('file.changed', {
      path,
      change,
      additions,
      deletions,
      ...(diff === undefined ? {} : { diff }),
      ...(diffRef === undefined ? {} : { diff_ref: diffRef }),
    });
  }

  plan(items: DataOf<'plan.updated'>['items']): this {
    return this.push('plan.updated', { items });
  }

  approval(
    id: string,
    callId: string | undefined,
    details: unknown,
    kind: 'tool' | 'question' = 'tool',
  ): this {
    return this.push('approval.requested', {
      approval_id: id,
      ...(callId === undefined ? {} : { call_id: callId }),
      kind,
      details,
    });
  }

  resolved(id: string, decision: DataOf<'approval.resolved'>['decision'], by: string): this {
    return this.push('approval.resolved', { approval_id: id, decision, by });
  }

  usage(model: string, input: number, cacheRead: number, cacheWrite: number, output: number): this {
    return this.push('usage', {
      model,
      input,
      cache_read: cacheRead,
      cache_write: cacheWrite,
      output,
    });
  }

  system(data: DataOf<'system'>, origin: ThreadEventV1['origin'] = 'system'): this {
    return this.push('system', data, origin, undefined);
  }
}

// ---------------------------------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------------------------------

export interface FixtureBucketRef {
  /** The bucket label, such as `claude-pool-02`. */
  label: string;
}

export interface FixtureThread {
  number: number;
  title: string;
  goal: string;
  agent: ThreadAgent;
  model: string;
  /** The chosen reasoning effort; absent: the model's default (`null` on the wire). */
  effort?: Effort;
  /** Fast mode (a model with `fast` only); absent: off. */
  fast?: boolean;
  /** `Thread.context_usage`: the agent's last report; absent: none yet (`null` on the wire). */
  context_usage?: { used: number; window: number };
  owner: string;
  collaborators?: string[];
  viewers?: string[];
  status: ThreadStatus;
  waiting_reason?: 'reply' | 'approval' | 'capacity';
  /** Minutes before the fixture "now" that the thread was created. */
  createdMin: number;
  /** Minutes before "now" that the thread ended (done or failed). */
  endedMin?: number;
  task?: { ref: string; title: string; chip_state: string };
  /** `Thread.loop_run`: the chip of the loop that started the run (the ref may be `L-3/run-212`). */
  loopRun?: EntityChip;
  /** The skills and tools the machine carries (the context pane's Wrapt section). */
  wrapt?: WraptView;
  /** The library skills the thread pinned, `[name, version]` (ADR-0094). */
  skills?: [name: string, version: number][];
  size: SandboxSize;
  /** The name of the project in `FIXTURE_PROJECTS` the thread was started in. */
  project?: string;
  repos: [repo: string, branch: string][];
  autonomy: 'autonomous' | 'ask' | 'auto';
  driver?: 'none' | 'chat' | 'console';
  bucket?: string;
  machine?: { label: string; zone: string };
  /** `Thread.runner`: the runner and its capability facts (the header chip). Absent: no chip. */
  runner?: {
    name: string;
    kind: string;
    /** The state words of the chip's dot and popover (OV4e); absent: no dot. */
    state?: RunnerOption['state'];
    last_seen?: string | null;
    running?: number | null;
    max_running?: number | null;
    isolation?: string;
    persistence?: string;
    snapshots?: boolean;
    docker_in_thread?: string;
    egress: string;
    runs_as?: string;
    console?: string;
    /** Whether the thread's agent has a console on its machine (OS5c-2); absent: an older server. */
    agent_console?: boolean;
  };
  steps?: Partial<Record<(typeof STEP_DEFS)[number][0], 'pending' | 'running' | 'done' | 'failed'>>;
  result?: string;
  failure?: {
    class: 'boot' | 'repo_access' | 'driver_failed' | 'timeout' | 'other';
    detail: string;
  };
  queuePosition?: number;
  queueEstimateMin?: number;
  dirty?: boolean;
  /** The uncommitted changes threadd reported (TC8): per repo, `[path, +, −, status]` rows. */
  git?: {
    repo: string;
    ahead: number;
    files: [path: string, additions: number, deletions: number, status: GitFileStatus][];
  }[];
  context?: { ref: string; title: string; chip_state: string | null; note: string }[];
  prs?: {
    repo: string;
    number: number;
    state: 'open' | 'merged' | 'closed';
    draft?: boolean;
    /** The server's derived status; defaults to merged, closed, draft or open from the rest. */
    status?: PrStatus;
    /** The check suites with runs on the head; defaults to none. */
    checks?: PrChecks;
    /** The branch it merges into, as GitHub named it; defaults to none (unread). */
    base_ref?: string;
  }[];
  usage?: {
    model: string;
    input: number;
    cache_read: number;
    cache_write: number;
    output: number;
  }[];
  machineSeconds?: number;
  script: Script;
  /** Pending approvals' views; resolved ones are derived from `approval.resolved` events. */
  private?: boolean;
}

const GATE_DIFF = `--- a/internal/gate/comment.go
+++ b/internal/gate/comment.go
@@ -38,9 +38,21 @@ import (
 	"acme.example/app/internal/report"
 )

-func renderGateComment(r GateResult) string {
-	return fmt.Sprintf("### Quality Check: %d tests failing", len(r.Failing))
+// maxRows caps the table in the PR comment.
+const maxRows = 15
+
+type FailingTest struct {
+	ID, Title, Source string
+	Distance          int
+}
+
+func renderGateComment(r GateResult) string {
+	us := sortByDistance(r.Failing)
+	var b strings.Builder
+	fmt.Fprintf(&b, "### Quality Check: %d tests failing\\n", len(us))
+	for _, s := range us[:min(len(us), maxRows)] {
+		fmt.Fprintf(&b, "| %s %s | %s |\\n", s.ID, s.Title, s.Source)
+	}
+	return b.String()
 }
`;

const TESTS_DIFF = `--- a/internal/gate/comment_test.go
+++ b/internal/gate/comment_test.go
@@ -0,0 +1,9 @@
+package gate
+
+import "testing"
+
+func TestRenderGateComment(t *testing.T) {
+	got := renderGateComment(GateResult{Failing: fixtureTests(20)})
+	if rows := strings.Count(got, "\\n| "); rows != maxRows {
+		t.Fatalf("rows = %d, want %d", rows, maxRows)
+	}
+}
`;

/** A long tool output, served by `GET /blobs/{id}` (the event carries `output_ref`). */
export const FIXTURE_BLOBS: Record<string, string> = {
  [uuid('b100', 1)]: [
    '=== RUN   TestRenderGateComment',
    '--- PASS: TestRenderGateComment (0.00s)',
    '=== RUN   TestRenderGateCommentSortsByDistance',
    '--- PASS: TestRenderGateCommentSortsByDistance (0.00s)',
    'PASS',
    'ok  \tacme.example/app/internal/gate\t0.84s',
  ].join('\n'),
  [uuid('b100', 2)]: TESTS_DIFF,
};

function th1(): Script {
  return new Script()
    .user(
      'Pick up [[T-205]]. Northwind asked for this on Friday’s call: when the Quality Check fails, the PR comment should list which tests are failing, not just the count.',
      MAYA,
      0,
    )
    .startTurn(MAYA)
    .reasoning(
      'Read the call first, then check how often the gate fails and how many tests are failing.',
    )
    .tool(
      'c-1',
      'mcp',
      'meetings.search',
      { query: 'quality check PR comment', company: 'Northwind' },
      {
        summary: '1 meeting, 3 matches',
        output:
          'M-40 Northwind: pilot week 3 check-in (Oct 16)\n02:10 Marcus Dale: "Right now the PR comment just says seven tests failing. Our reviewers want the list, with links..."\n03:15 Marcus Dale: "Sorting by the diff would be great. Cap it, though."',
      },
      'meetings',
    )
    .tool(
      'c-2',
      'mcp',
      'product.query',
      { event: 'quality_check_failed', workspace: 'northwind', range: '30d' },
      {
        summary: '184 events',
        output:
          '184 failed gate runs in 30 days\n61% on PRs touching billing/*\nmedian failing tests per run: 4 (p90: 19)',
      },
      'product',
    )
    .subagent(
      'toolu_01Qm4xTn8Ls2vRk7YdWc3EaP',
      {
        subagent_type: 'Explore',
        description: 'Find the gate comment renderer and its tests',
        prompt:
          'Find where the Quality Check PR comment is rendered and which tests cover it. Report file paths and function names only.',
      },
      (s) =>
        s
          .tool(
            'toolu_01Hb9uJq2NzXa5MfVe6TgCy1',
            'shell',
            'Bash',
            { command: 'rg -n "renderGateComment|GateResult" internal/' },
            {
              summary: '6 matches',
              output:
                'internal/gate/comment.go:41:func renderGateComment(r GateResult) string {\ninternal/gate/result.go:12:type GateResult struct {\ninternal/gate/comment_test.go:18:func TestRenderGateComment(t *testing.T) {',
              exit_code: 0,
            },
          )
          .tool(
            'toolu_01Wd5pKr3ZcTv8LjYn1BsQxA',
            'shell',
            'Bash',
            { command: 'ls internal/gate/testdata' },
            {
              summary: '3 files',
              output: 'comment-fail.golden\ncomment-pass.golden\ncomment-empty.golden',
              exit_code: 0,
            },
          ),
      {
        output:
          'The comment is built by `renderGateComment` in internal/gate/comment.go:41. `TestRenderGateComment` in comment_test.go compares it with the golden files in internal/gate/testdata. `GateResult` has only counts today, no per-test data.',
        seconds: 41,
      },
    )
    .agent(
      'From the call and the data: reviewers want the list, sorted by relevance, and capped. Failures have a median of 4 failing tests, but p90 is 19, so the cap matters.\n\nPlan:\n1. Extend `GateResult` with the failing tests (id, title, source file).\n2. Render them as a collapsible table in the GitHub comment.\n3. Add golden tests for the comment renderer.\n\nStarting with 1.',
      'm-1',
    )
    .plan([
      { text: 'Extend GateResult with the failing tests', status: 'completed' },
      { text: 'Render a collapsible table in the PR comment', status: 'completed' },
      { text: 'Sort by distance from the diff and cap the rows', status: 'in_progress' },
      { text: 'Add golden tests for the comment renderer', status: 'pending' },
    ])
    .tool(
      'c-3',
      'search',
      'rg',
      { pattern: 'func renderGateComment', path: 'internal/' },
      {
        summary: '1 match',
        output: 'internal/gate/comment.go:41:func renderGateComment(r GateResult) string {',
      },
    )
    .tool('c-4', 'edit', 'Edit', { path: 'internal/gate/comment.go' }, { summary: '+48 −06' })
    .file('internal/gate/comment.go', 'modified', 48, 6, GATE_DIFF)
    .tool(
      'c-5',
      'shell',
      'Bash',
      { command: 'go test ./internal/gate/...' },
      {
        summary: 'ok · 12 passed',
        output_ref: `blob:${uuid('b100', 1)}`,
        exit_code: 0,
      },
    )
    .agent(
      'Renderer done and tested. A failing gate now posts:\n\n```md\n### Quality Check: 7 tests failing\n<details><summary>Show failing tests</summary>\n\n| Test | Closest file in this PR |\n|---|---|\n| BIL-14 Proration on mid-cycle upgrade | billing/proration.go |\n| BIL-22 Credit notes round to cents | billing/credit.go |\n| … 5 more |  |\n</details>\n```',
      'm-2',
    )
    .endTurn()
    .user(
      'Looks right. Cap at 15 rows and sort by risk: tests whose sources are in the changed files first.',
      MAYA,
      65,
    )
    .startTurn(MAYA)
    .agent(
      'Sorting by distance from the diff: 0 when a test’s source is in a changed file, 1 for the same package, 2 otherwise. Ties break on test ID.',
      'm-3',
    )
    .tool('c-6', 'edit', 'Edit', { path: 'internal/gate/comment.go' }, { summary: '+14 −03' })
    .subagent(
      'toolu_01Jt7cVa4RmEy9NhLs2KqXbD',
      {
        subagent_type: 'General',
        description: 'Write golden tests for the 15-row cap',
        prompt:
          'Add golden tests for renderGateComment with 0, 4, 15 and 19 failing tests. The 19 case shows 15 rows and “4 more”. Rows sort by distance from the diff, then by test ID.',
      },
      (s) =>
        s
          .tool(
            'toolu_01Pe3gYb6TnUc8RwHj4MzVsF',
            'edit',
            'Edit',
            { path: 'internal/gate/testdata/comment-19.golden' },
            {
              summary: '+24',
              output:
                '### Quality Check: 19 tests failing\n<details><summary>Show failing tests</summary>\n…\n| … 4 more |  |',
            },
          )
          .tool(
            'toolu_01Cx8nLd5QsWk2YaRf7HpTjG',
            'shell',
            'Bash',
            { command: 'go test ./internal/gate/... -run TestRenderGateComment/cap' },
            'running',
          ),
      'running',
    )
    .file('internal/gate/comment_test.go', 'created', 9, 0, undefined, `blob:${uuid('b100', 2)}`)
    .system({
      code: 'pr.linked',
      text: 'Pull request linked',
      repo: 'acme-app',
      number: 412,
      url: 'https://github.example/acme/acme-app/pull/412',
      state: 'open',
    })
    .tool(
      'c-7',
      'shell',
      'Bash',
      { command: 'go test ./internal/gate/... -run TestRenderGateComment' },
      'running',
    )
    .usage('claude-opus-5-5', 182_400, 1_240_000, 96_200, 21_800);
}

function th2(): Script {
  return new Script()
    .user(
      'How is [[AB-14]] doing? Do we have enough data to call it? Use web analytics for the traffic forecast.',
      TOM,
      0,
    )
    .startTurn(TOM)
    .tool(
      'c-1',
      'mcp',
      'experiments.get',
      { key: 'AB-14' },
      {
        summary: '2 variants · day 14 of 14',
        output:
          'A Monthly default: 196 / 4,812 (4.07%)\nB Annual default:  221 / 4,790 (4.61%)\nplanned: 7,200 per arm',
      },
      'ab',
    )
    .tool(
      'c-2',
      'mcp',
      'web.query',
      { page: '/pricing', metric: 'visitors', range: '28d', group: 'day' },
      {
        summary: '28 rows',
        output:
          'mean 686 visitors/day (weekdays 790, weekends 430)\nOct 8 spike: 1,960 (Hacker News)',
      },
      'web',
    )
    .agent(
      'B leads by about 13% on checkout starts, with roughly a 90% probability of beating control. That isn’t enough to call it: the 14-day window ends today at 67% of the planned sample (9,602 of 14,400 visitors).\n\nAt about 690 pricing visitors a day you reach the plan in 7 more days. Guardrail is flat: 3 downgrade requests on B vs 2 on control.\n\nRecommendation: extend to 21 days (ends Oct 27), which matches [[T-224]]. Want me to write this up as a note on [[N-2]]?',
      'm-1',
    )
    .endTurn();
}

function th3(): Script {
  return new Script()
    .user(
      'Build the webinar landing page from [[N-8]] and draft the three emails. Track registration as webinar_registered with UTM.',
      TOM,
      0,
    )
    .startTurn(TOM)
    .tool(
      'c-1',
      'mcp',
      'web.events.define',
      { name: 'webinar_registered', props: ['utm_source', 'utm_campaign'] },
      {
        summary: 'event defined',
        output: 'webinar_registered → custom event, collected from acme-website',
      },
      'web',
    )
    .agent(
      'Landing page is live in staging at /webinar/reports. PR #409 merged. The three emails are drafted in [[N-8]] under Channels.', // color-check-ignore: a pull request number, not a colour
      'm-1',
      110,
    )
    .endTurn()
    .system({ code: 'finished', text: 'Finished: PR #409 merged to staging' }); // color-check-ignore: a pull request number, not a colour
}

function th4(): Script {
  return new Script()
    .user(
      'Work on [[T-211]]. Design is in [[N-5]]. Start with joining from the calendar event; recording already works for Zoom.',
      INES,
      0,
    )
    .startTurn(INES)
    .tool(
      'c-1',
      'mcp',
      'notes.get',
      { key: 'N-5' },
      {
        summary: 'Recorder bot design',
        output: 'Join every calendar event with a Zoom or Meet link unless marked private...',
      },
      'notes',
    )
    .agent(
      'I’ll poll the shared calendar every minute, pick events starting in the next 2 minutes with a Meet link, and launch a headless browser that joins as "Acme Recorder". It posts a consent notice in the chat on join.',
      'm-1',
    )
    .tool(
      'c-2',
      'shell',
      'Bash',
      { command: 'go test ./recorder/calendar/...' },
      {
        summary: 'ok · 9 passed',
        output: 'ok  \twrapt/recorder/calendar\t1.12s',
        exit_code: 0,
      },
    )
    .subagent(
      'toolu_01Ar6vKm2TdXq9LsYe4NbCwH',
      {
        subagent_type: 'Explore',
        description: 'Read the Meet join flow in N-5',
        prompt:
          'Read N-5 and recorder/meet. List what the bot does from joining to leaving, and what is missing for Google Meet.',
      },
      (s) =>
        s.tool(
          'toolu_01Zk4hSf8UqNy3PcMw7RjDvB',
          'mcp',
          'notes.get',
          { key: 'N-5' },
          {
            summary: 'Recorder bot design',
            output: 'Join every calendar event with a Zoom or Meet link unless marked private...',
          },
          'notes',
        ),
      {
        output:
          'Zoom joins through the SDK. Meet has no join code yet: it needs a headless browser, a consent message in the chat, and a retry while the host admits the bot.',
        seconds: 28,
      },
    )
    .agent(
      'Joining works in staging. Now handling the case where the host has to admit the bot: retry for 5 minutes, then give up and mark the meeting "not recorded". I asked a subagent to run the e2e suite in parallel.',
      'm-2',
      256,
    )
    .subagent(
      'toolu_01Gf9bXe3WrLy5KsTn2QmHaC',
      {
        subagent_type: 'General',
        description: 'Run the recorder e2e suite on staging',
        prompt:
          'Start the Meet e2e stack and run the join tests against staging. Report failures with the log lines around them.',
      },
      (s) =>
        s
          .tool(
            'toolu_01Ny2dQv7MjPb4UcZs8LeTxW',
            'shell',
            'Bash',
            { command: 'ls e2e/' },
            {
              summary: '4 files',
              output: 'meet.yml\nzoom.yml\nfixtures/\nREADME.md',
              exit_code: 0,
            },
          )
          .tool(
            'toolu_01Vh5sTa9CkRw3YqNj6DfBmE',
            'shell',
            'Bash',
            { command: 'docker compose -f e2e/meet.yml up --abort-on-container-exit' },
            'running',
          )
          .approval('ap-sub-1', 'toolu_01Vh5sTa9CkRw3YqNj6DfBmE', {
            tool: 'Bash',
            command: 'docker compose -f e2e/meet.yml up --abort-on-container-exit',
            reason: 'Starts the Meet e2e stack (3 containers) in the machine.',
          }),
      'running',
    )
    .tool('c-3', 'edit', 'Edit', { path: 'recorder/meet/join.go' }, 'running');
}

function th5(): Script {
  return new Script()
    .user(
      'Weekly digest: stage changes, overdue next actions, and companies with new web or product signals.',
      MAYA,
      0,
    )
    .startTurn()
    .tool(
      'c-1',
      'mcp',
      'crm.cards',
      { changed_since: '7d' },
      {
        summary: '6 cards',
        output: 'Halcyon Pay: Contacted → Demo\nKestrel Robotics: new (Inbound)\n...',
      },
      'crm',
    )
    .agent(
      'Two overdue follow-ups ([[C-brightline]], [[T-203]]). New signals: [[C-kestrel]] read pricing three times; [[C-halcyon]] read the security page twice after the demo.',
      'm-1',
      6,
    )
    .endTurn()
    .system({ code: 'finished', text: 'Finished: Digest posted' });
}

function th6(): Script {
  return new Script()
    .user(
      'Check every link in the docs and fix the broken ones. Push the branch when it is clean.',
      TOM,
      0,
    )
    .startTurn(TOM)
    .tool(
      'c-1',
      'shell',
      'Bash',
      { command: 'linkcheck docs/' },
      {
        summary: '3 broken',
        output:
          'docs/setup.md:12  404  https://old.example/guide\ndocs/api.md:40  301 → /v2/api\ndocs/faq.md:8  404  https://gone.example/faq',
        exit_code: 1,
      },
    )
    .tool('c-2', 'edit', 'Edit', { path: 'docs/setup.md' }, { summary: '+1 −1' })
    .approval('ap-1', undefined, { tool: 'Bash', command: 'git push origin docs/link-check' })
    .resolved('ap-1', 'allow_once', TOM)
    .tool(
      'c-3',
      'shell',
      'Bash',
      { command: 'git push origin docs/link-check' },
      {
        summary: 'pushed',
        output:
          'To github.example:acme/acme-website.git\n * [new branch]      docs/link-check -> docs/link-check',
        exit_code: 0,
      },
    )
    .agent('Pushed `docs/link-check`. I would also like to open the pull request.', 'm-1')
    .tool('c-4', 'shell', 'Bash', { command: 'gh pr create --fill' }, 'running')
    .approval('ap-2', 'c-4', {
      tool: 'Bash',
      command: 'gh pr create --fill',
      reason: 'Creates a pull request',
    });
}

function th7(): Script {
  return new Script().system({
    code: 'thread.failed',
    text: 'The Wrapt GitHub App cannot access acme-crm.',
  });
}

function th10(): Script {
  return new Script()
    .user('Draft release notes for 2026.10.18 from the merged pull requests.', TOM, 0)
    .startTurn(TOM)
    .tool(
      'c-1',
      'shell',
      'Bash',
      { command: 'gh pr list --state merged --limit 20' },
      {
        summary: '14 pull requests',
        output: '#398 Faster gate comments\n#401 Fix invite expiry\n#403 Recorder joins Meet', // color-check-ignore: a pull request number, not a colour
        exit_code: 0,
      },
    )
    .agent(
      'Drafted notes for 14 pull requests in [[N-12]]. Tell me if you want them grouped by area.',
      'm-1',
    )
    .endTurn()
    .system({ code: 'suspended', text: 'Suspended after 30 minutes without activity' });
}

const task = (ref: string, title: string, chip_state: string) => ({ ref, title, chip_state });

export const FIXTURE_THREADS: readonly FixtureThread[] = [
  {
    number: 1,
    title: 'Quality Check: failing tests in PR comment',
    goal: 'Pick up T-205: list the failing tests in the Quality Check PR comment.',
    agent: 'claude',
    model: 'claude-opus-5-5',
    effort: 'high',
    context_usage: { used: 620_000, window: 1_000_000 },
    owner: MAYA,
    collaborators: [TOM],
    status: 'running',
    createdMin: 92,
    task: task('T-205', 'Quality Check: list failing tests in the PR comment', 'in_progress'),
    size: '8x32',
    project: 'Acme',
    repos: [['acme-app', 'feat/qc-pr-comment']],
    autonomy: 'autonomous',
    driver: 'chat',
    skills: [
      ['release-notes', 3],
      ['pr-checklist', 2],
    ],
    wrapt: {
      skills: ['wrapt-context', 'wrapt-writes', 'campaigns-plan'],
      tools: ['acme CLI 0.31', 'wrapt MCP server'],
    },
    bucket: 'claude-pool-02',
    machine: { label: 'vm-7f2c', zone: 'fra1' },
    dirty: true,
    // The mockup's TH-1 (`mockup/data.js`, `changes`).
    git: [
      {
        repo: 'acme-app',
        ahead: 2,
        files: [
          ['internal/gate/comment.go', 62, 9, 'modified'],
          ['internal/gate/comment_test.go', 41, 0, 'added'],
        ],
      },
    ],
    context: [
      {
        ref: 'M-40',
        title: 'Northwind: pilot week 3 check-in',
        chip_state: 'done',
        note: 'The request',
      },
      { ref: 'N-9', title: 'Quality Check spec', chip_state: null, note: '' },
    ],
    // The mockup's TH-1 failing PR (D6): 2 of 9 check suites failed.
    prs: [
      {
        repo: 'acme-app',
        number: 412,
        state: 'open',
        status: 'checks_failed',
        checks: { total: 9, failed: 2, pending: 0 },
      },
    ],
    usage: [
      {
        model: 'claude-opus-5-5',
        input: 182_400,
        cache_read: 1_240_000,
        cache_write: 96_200,
        output: 21_800,
      },
    ],
    machineSeconds: 5_520,
    script: th1(),
  },
  {
    number: 2,
    title: 'Interim read on AB-14 pricing test',
    goal: 'How is AB-14 doing? Do we have enough data to call it?',
    agent: 'codex',
    model: 'gpt-6.1-sol',
    effort: 'high',
    owner: TOM,
    collaborators: [MAYA],
    status: 'idle',
    waiting_reason: 'reply',
    createdMin: 178,
    task: task('T-224', 'Extend the AB-14 pricing test to 21 days', 'todo'),
    size: '4x16',
    project: 'Website',
    repos: [['acme-website', 'main']],
    autonomy: 'autonomous',
    driver: 'chat',
    bucket: 'codex-pool-01',
    machine: { label: 'vm-31ad', zone: 'fra1' },
    usage: [
      { model: 'gpt-6.1-sol', input: 41_000, cache_read: 220_000, cache_write: 0, output: 5_300 },
    ],
    machineSeconds: 880,
    script: th2(),
  },
  {
    number: 3,
    title: 'Webinar landing page and email sequence',
    goal: 'Build the webinar landing page from N-8 and draft the three emails.',
    agent: 'claude',
    model: 'claude-opus-5-5',
    owner: TOM,
    status: 'done',
    createdMin: 1_660,
    endedMin: 1_540,
    task: task('T-207', 'Webinar landing page and emails', 'done'),
    size: '4x16',
    project: 'Website',
    repos: [['acme-website', 'webinar-nov5']],
    autonomy: 'autonomous',
    driver: 'none',
    machine: { label: 'vm-55c1', zone: 'fra1' },
    result: 'PR #409 merged to staging', // color-check-ignore: a pull request number, not a colour
    // Two pull requests, as the mockup's TH-3 (TC9a): the chip shows the merged one, and the
    // popover lists both.
    prs: [
      { repo: 'acme-website', number: 407, state: 'closed' },
      { repo: 'acme-website', number: 409, state: 'merged', base_ref: 'staging' },
    ],
    usage: [
      {
        model: 'claude-opus-5-5',
        input: 96_000,
        cache_read: 610_000,
        cache_write: 40_000,
        output: 14_100,
      },
    ],
    machineSeconds: 7_080,
    script: th3(),
  },
  {
    number: 4,
    title: 'Recorder bot joins Meet from the calendar',
    goal: 'Work on T-211: the recorder joins Meet from the calendar event.',
    agent: 'claude',
    model: 'claude-opus-5-5',
    owner: INES,
    collaborators: [MAYA],
    status: 'running',
    createdMin: 285,
    task: task('T-211', 'Recorder bot joins Meet from the calendar', 'in_progress'),
    size: '8x32',
    repos: [['harness', 'feat/meet-bot']],
    // The mockup's TH-4 draft (TC9a, kept so Draft stays covered), whose 9 check suites passed
    // ("Checks pass", TC9b).
    prs: [
      {
        repo: 'harness',
        number: 429,
        state: 'open',
        draft: true,
        checks: { total: 9, failed: 0, pending: 0 },
      },
    ],
    autonomy: 'autonomous',
    driver: 'chat',
    bucket: 'claude-pool-01',
    machine: { label: 'vm-0b9e', zone: 'fra1' },
    runner: {
      name: 'default',
      kind: 'docker',
      isolation: 'vm',
      persistence: 'volume',
      snapshots: true,
      docker_in_thread: 'privileged-vm',
      egress: 'open',
    },
    usage: [
      {
        model: 'claude-opus-5-5',
        input: 120_500,
        cache_read: 880_000,
        cache_write: 52_000,
        output: 17_300,
      },
    ],
    machineSeconds: 16_200,
    script: th4(),
  },
  {
    number: 5,
    title: 'Weekly pipeline digest',
    goal: 'Weekly digest: stage changes, overdue next actions, and new signals.',
    agent: 'claude',
    model: 'claude-sonnet-5-5',
    owner: MAYA,
    status: 'done',
    createdMin: 1_800,
    endedMin: 1_794,
    task: task('T-193', 'Weekly pipeline digest', 'done'),
    loopRun: { ref: 'L-3', title: 'Weekly product digest', chip_state: 'active', state: 'active' },
    size: '2x8',
    repos: [],
    autonomy: 'autonomous',
    driver: 'none',
    machine: { label: 'vm-12aa', zone: 'fra1' },
    result: 'Digest posted',
    usage: [
      {
        model: 'claude-sonnet-5-5',
        input: 18_000,
        cache_read: 40_000,
        cache_write: 3_000,
        output: 2_100,
      },
    ],
    machineSeconds: 360,
    script: th5(),
  },
  {
    number: 6,
    title: 'Fix the broken links in the docs',
    goal: 'Check every link in the docs and fix the broken ones.',
    agent: 'claude',
    model: 'claude-sonnet-5-5',
    effort: 'medium',
    owner: TOM,
    collaborators: [MAYA],
    viewers: [INES],
    status: 'idle',
    waiting_reason: 'approval',
    createdMin: 40,
    size: '4x16',
    project: 'Website',
    repos: [['acme-website', 'docs/link-check']],
    // Ready to merge: every one of the 9 check suites passed (mockup TH-6; D6).
    prs: [
      {
        repo: 'acme-website',
        number: 433,
        state: 'open',
        status: 'ready',
        checks: { total: 9, failed: 0, pending: 0 },
      },
    ],
    autonomy: 'ask',
    driver: 'chat',
    bucket: 'claude-pool-02',
    machine: { label: 'vm-9d4e', zone: 'fra1' },
    runner: {
      name: 'host-mac',
      kind: 'host',
      isolation: 'process',
      persistence: 'directory',
      snapshots: false,
      docker_in_thread: 'none',
      egress: 'open',
      runs_as: 'server-user',
    },
    usage: [
      {
        model: 'claude-sonnet-5-5',
        input: 22_000,
        cache_read: 90_000,
        cache_write: 6_000,
        output: 3_200,
      },
    ],
    machineSeconds: 1_700,
    script: th6(),
  },
  {
    number: 7,
    title: 'CRM enrichment script review',
    goal: 'Review the enrichment script in acme-crm and suggest fixes.',
    agent: 'claude',
    model: 'claude-opus-5-5',
    owner: MAYA,
    status: 'failed',
    createdMin: 600,
    endedMin: 598,
    size: '4x16',
    repos: [['acme-crm', 'main']],
    autonomy: 'autonomous',
    driver: 'none',
    steps: {
      reserve_capacity: 'done',
      start_vm: 'done',
      attach_workspace: 'done',
      fetch_repos: 'failed',
    },
    failure: { class: 'repo_access', detail: 'The Wrapt GitHub App cannot access acme-crm.' },
    script: th7(),
  },
  {
    number: 8,
    title: 'Add a retry button to failed imports',
    goal: 'Add a retry button to failed task imports and cover it with a test.',
    agent: 'claude',
    model: 'claude-opus-5-5',
    owner: MAYA,
    status: 'provisioning',
    createdMin: 2,
    size: '4x16',
    repos: [['harness', 'th-8/retry-button']],
    // Checks running: 3 of 9 check suites have not finished (mockup TH-12).
    prs: [
      {
        repo: 'harness',
        number: 427,
        state: 'open',
        status: 'checks_pending',
        checks: { total: 9, failed: 0, pending: 3 },
      },
    ],
    autonomy: 'autonomous',
    driver: 'none',
    steps: { reserve_capacity: 'running' },
    script: new Script(),
  },
  {
    number: 9,
    title: 'Summarise last week’s support threads',
    goal: 'Summarise last week’s support threads by theme.',
    agent: 'claude',
    model: 'claude-sonnet-5-5',
    owner: TOM,
    status: 'queued',
    createdMin: 1,
    size: '2x8',
    repos: [],
    autonomy: 'autonomous',
    driver: 'none',
    queuePosition: 1,
    queueEstimateMin: -18,
    script: new Script(),
  },
  {
    number: 10,
    title: 'Release notes for 2026.10.18',
    goal: 'Draft release notes for 2026.10.18 from the merged pull requests.',
    agent: 'claude',
    model: 'claude-sonnet-5-5',
    owner: TOM,
    status: 'suspended',
    createdMin: 420,
    size: '4x16',
    repos: [['harness', 'main']],
    autonomy: 'autonomous',
    driver: 'none',
    machine: { label: 'vm-e2b7', zone: 'fra1' },
    usage: [
      {
        model: 'claude-sonnet-5-5',
        input: 14_000,
        cache_read: 30_000,
        cache_write: 2_000,
        output: 1_900,
      },
    ],
    machineSeconds: 900,
    script: th10(),
  },
];

/**
 * The mockup's TH-12, an OpenCode thread whose Console has the agent (OS5c-2): a message from the
 * chat, then one typed in the terminal. Not part of the default world (`wrapt.mock.opencode`).
 */
export const OPENCODE_THREAD: FixtureThread = {
  number: 12,
  title: 'Fix the flaky retry in the exporter',
  goal: 'The exporter retries three times and then drops the batch. Find out why and fix it.',
  agent: 'opencode',
  model: 'anthropic/claude-opus-5-5',
  effort: 'high',
  owner: MAYA,
  status: 'idle',
  createdMin: 60,
  size: '8x32',
  project: 'Website',
  repos: [['acme-website', 'th-12/fix']],
  autonomy: 'autonomous',
  driver: 'console',
  machine: { label: 'vm-5c10', zone: 'fra1' },
  runner: {
    name: 'lab-docker',
    kind: 'docker',
    isolation: 'container',
    persistence: 'volume',
    snapshots: true,
    docker_in_thread: 'unprivileged',
    egress: 'open',
    console: 'tunnel',
    agent_console: true,
  },
  script: new Script()
    .user(
      'The exporter retries three times and then drops the batch. Find out why and fix it.',
      MAYA,
      1,
    )
    .startTurn(MAYA)
    .tool(
      'oc-1',
      'shell',
      'bash',
      { command: 'go test ./internal/export/...' },
      {
        summary: 'go test ./internal/export/...',
        output: 'ok  \tacme/internal/export\t0.41s',
        exit_code: 0,
      },
    )
    .agent(
      'The backoff resets after each partial write, so a slow batch never reaches the cap. I changed it to keep the counter across partial writes and pushed `th-12/fix`.',
      'oc-m1',
      26,
    )
    .endTurn()
    .system({ code: 'driver.switched', text: 'Console has the agent.', to: 'console' })
    .inConsole((s) =>
      s
        .user('Add a test for the partial write.', MAYA, 30)
        .startTurn()
        .agent('Added `TestRetryAcrossPartialWrites`; it fails without the fix.', 'oc-m2', 32)
        .endTurn(),
    ),
};

/**
 * Home's HL4 day (`wrapt.mock.homeDay`, plan E10): Maya's thread that failed at 08:00 in Berlin on
 * 2026-10-20, the day the visual baselines freeze the clock on. It is not in `FIXTURE_THREADS`, so
 * the other screens keep their world; `seedMockHomeDayThreads()` adds it.
 */
export const HOME_DAY_THREAD: FixtureThread = {
  number: 11,
  title: 'Backfill missing company domains',
  goal: 'Backfill the missing company domains in acme-crm from the website field.',
  agent: 'claude',
  model: 'claude-opus-5-5',
  owner: MAYA,
  status: 'failed',
  // Minutes from 2026-10-20T06:00Z to the fixture "now".
  createdMin: (THREADS_BASE_TIME - Date.UTC(2026, 9, 20, 6, 0, 0)) / MIN + 25,
  endedMin: (THREADS_BASE_TIME - Date.UTC(2026, 9, 20, 6, 0, 0)) / MIN,
  size: '4x16',
  repos: [['acme-crm', 'main']],
  autonomy: 'autonomous',
  driver: 'none',
  steps: {
    reserve_capacity: 'done',
    start_vm: 'done',
    attach_workspace: 'done',
    fetch_repos: 'failed',
  },
  failure: { class: 'timeout', detail: 'The import step ran past its 20 minute limit.' },
  script: th7(),
};

// ---------------------------------------------------------------------------------------------
// Approvals of the fixtures: derived from their events
// ---------------------------------------------------------------------------------------------

export function approvalsOf(
  events: readonly ThreadEventV1[],
  userFor: (id: string) => string | null = (id) => id,
): ApprovalView[] {
  const views = new Map<string, ApprovalView>();
  for (const event of events) {
    if (event.kind === 'approval.requested') {
      views.set(event.data.approval_id, {
        id: event.data.approval_id,
        kind: event.data.kind,
        tool:
          typeof event.data.details === 'object' && event.data.details !== null
            ? ((event.data.details as { tool?: string }).tool ?? null)
            : null,
        request: event.data.details,
        status: 'pending',
        decision: null,
        decided_by: null,
        decided_at: null,
        message: null,
        requested_at: event.at,
        ...(event.parent === undefined ? {} : { subagent: event.parent }),
      });
    } else if (event.kind === 'approval.resolved') {
      const view = views.get(event.data.approval_id);
      if (view)
        views.set(view.id, {
          ...view,
          status: 'resolved',
          decision: event.data.decision,
          decided_by: userFor(event.data.by ?? '') ?? null,
          decided_at: event.at,
          message: event.data.message ?? null,
        });
    }
  }
  return [...views.values()];
}

// ---------------------------------------------------------------------------------------------
// Accounts (mockup `ACCOUNTS`)
// ---------------------------------------------------------------------------------------------

export type FixtureBucket = Omit<PoolBucket, 'in_use' | 'holders' | 'credential'> & {
  credentialType: CredentialType;
  fingerprint: string;
};

/** The credential type of each provider (the server's `credential_type_of`, ADR-0118 OS5c-1). */
export const CREDENTIAL_OF: Readonly<Record<BucketProvider, CredentialType>> = {
  anthropic: 'claude_oauth_token',
  openai: 'codex_auth_json',
  anthropic_api: 'anthropic_api_key',
  openai_api: 'openai_api_key',
};

/** Whether the provider is an API-key account (billed per use, used by OpenCode). */
export const isApiKeyProvider = (provider: BucketProvider): boolean =>
  provider === 'anthropic_api' || provider === 'openai_api';

const bucket = (
  n: number,
  label: string,
  provider: BucketProvider,
  plan: string,
  status: PoolBucket['status'],
  five: number | null,
  week: number | null,
  extra: Partial<FixtureBucket> = {},
): FixtureBucket => ({
  id: uuid('c100', n),
  label,
  provider,
  plan,
  plan_source: 'credential',
  account_email: isApiKeyProvider(provider)
    ? null
    : `${label.replace(/-pool-\d+$/, '')}-${String(n)}@acme.example`,
  sharing: 'pooled',
  holder_id: null,
  slots: 1,
  status,
  cooling_until: null,
  last_error: null,
  last_checked_at: at(3),
  five_hour_pct: five,
  weekly_pct: week,
  version: 1,
  credentialType: CREDENTIAL_OF[provider],
  fingerprint: `sha256:${(0x4a1c + n * 0x1f3).toString(16)}…${(0x9b20 + n * 0x77).toString(16)}`,
  ...extra,
});

/** The projects of Admin > Projects: an umbrella repo, a multi-repo one and an archived one. */
export const FIXTURE_PROJECTS: readonly Project[] = [
  {
    id: uuid('e100', 1),
    name: 'Acme',
    description: 'Umbrella repo: app, CLI and docs',
    repos: [{ repo: 'acme-app', base_branch: 'main' }],
    skills: ['release-notes', 'pr-checklist'],
    include_builtins: true,
    open_threads: 0,
    archived_at: null,
    version: 1,
  },
  {
    id: uuid('e100', 2),
    name: 'Website',
    description: 'Marketing site and promo pages',
    repos: [
      { repo: 'acme-website', base_branch: 'main' },
      { repo: 'acme-promo', base_branch: 'trunk' },
    ],
    skills: ['release-notes'],
    include_builtins: true,
    open_threads: 0,
    archived_at: null,
    version: 1,
  },
  {
    id: uuid('e100', 3),
    name: 'Old CRM',
    description: 'Replaced by the Wrapt CRM',
    repos: [{ repo: 'acme-crm', base_branch: 'main' }],
    skills: [],
    include_builtins: true,
    open_threads: 0,
    archived_at: '2026-10-01T09:00:00.000Z',
    version: 2,
  },
];

export const FIXTURE_BUCKETS: readonly FixtureBucket[] = [
  bucket(1, 'claude-pool-01', 'anthropic', 'Claude Max', 'ok', 58, 64),
  bucket(2, 'claude-pool-02', 'anthropic', 'Claude Max', 'ok', 31, 41, { slots: 2 }),
  bucket(3, 'claude-pool-03', 'anthropic', 'Claude Max', 'cooling', 100, 97, {
    cooling_until: '2026-10-25T18:40:00.000Z',
  }),
  bucket(4, 'claude-pool-04', 'anthropic', 'Claude Max', 'ok', 0, 12),
  bucket(5, 'codex-pool-01', 'openai', 'ChatGPT Pro', 'ok', 22, 30),
  bucket(6, 'codex-pool-02', 'openai', 'ChatGPT Pro', 'ok', 0, 5),
  // An API key for OpenCode's Anthropic models: billed per use, no plan windows (OS5c-1).
  bucket(7, 'anthropic-api-01', 'anthropic_api', 'API key', 'ok', null, null, { slots: 2 }),
];

// ---------------------------------------------------------------------------------------------
// The start dialog's data
// ---------------------------------------------------------------------------------------------

const EFFORTS: ModelOption['efforts'] = ['low', 'medium', 'high', 'xhigh', 'max'];

/**
 * A model as the pinned agent lists it (OS5b-1, plan section 3): no context window (no listing
 * reports one), no default effort unless the agent names one (Codex does), plan mode for Claude
 * Code's models only, and fast mode only where Wrapt applies it (Claude Code).
 */
const listed = (id: string, label: string, extra: Partial<ModelOption> = {}): ModelOption => ({
  id,
  label,
  efforts: EFFORTS,
  default_effort: null,
  fast: false,
  plan_mode: false,
  context_window: null,
  ...extra,
});

/** The server's `model_options` per agent: what each pinned agent lists (Claude Code, Codex, a part of OpenCode's). */
export const FIXTURE_MODEL_OPTIONS: Record<ThreadAgent, ModelOption[]> = {
  claude: [
    listed('claude-opus-5-5', 'Opus 5.5', { fast: true, plan_mode: true }),
    listed('claude-fable-5-1', 'Fable 5.1', { plan_mode: true }),
    listed('claude-sonnet-5-5', 'Sonnet 5.5', { plan_mode: true }),
    listed('claude-haiku-5-5', 'Haiku 5.5', { plan_mode: true }),
  ],
  codex: [
    listed('gpt-6.1-sol', 'GPT-6.1-Sol', { default_effort: 'low' }),
    listed('gpt-6-astra', 'GPT-6-Astra', { default_effort: 'medium' }),
    listed('gpt-6-sol', 'GPT-6-Sol', { default_effort: 'medium' }),
    listed('gpt-6-luna', 'GPT-6-Luna', { default_effort: 'medium' }),
    listed('gpt-5.6-sol', 'GPT-5.6-Sol', { default_effort: 'medium' }),
    listed('gpt-5.6-terra', 'GPT-5.6-Terra', { default_effort: 'medium' }),
    listed('gpt-5.6-luna', 'GPT-5.6-Luna', { default_effort: 'medium' }),
    listed('gpt-5.5', 'GPT-5.5', {
      efforts: ['low', 'medium', 'high', 'xhigh'],
      default_effort: 'medium',
    }),
  ],
  // OpenCode lists every model of both vendors (90 at 2.4.6); the fixtures keep a few of each.
  opencode: [
    listed('anthropic/claude-opus-5-5', 'Claude Opus 5.5'),
    listed('anthropic/claude-sonnet-5-5', 'Claude Sonnet 5.5'),
    listed('anthropic/claude-haiku-5-5', 'Claude Haiku 5.5'),
    listed('anthropic/claude-fable-5-1', 'Claude Fable 5.1'),
    listed('openai/gpt-6.1-sol', 'GPT-6.1 Sol'),
    listed('openai/gpt-6-astra', 'GPT-6 Astra'),
  ],
};

/**
 * The dated snapshots OpenCode also lists for each vendor model, so this computer's list is as long
 * as a real one (about 90 at 2.4.6): the model menu keeps its place and scrolls its list.
 */
export const FIXTURE_OPENCODE_SNAPSHOTS: ModelOption[] = FIXTURE_MODEL_OPTIONS.opencode.flatMap(
  (m) =>
    ['2026-11-20', '2026-10-15', '2026-09-01', '2026-07-10'].map((day) =>
      listed(`${m.id}-${day.replaceAll('-', '')}`, `${m.label} (${day})`),
    ),
);

/** What OpenCode lists on a computer whose Ollama has three models (OS5d-1): they need no key. */
export const FIXTURE_LOCAL_MODELS: ModelOption[] = [
  listed('ollama/qwen3.8:27b', 'qwen3.8:27b', { efforts: [] }),
  listed('ollama/qwen4:35b-a3b', 'qwen4:35b-a3b', { efforts: [] }),
  listed('ollama/qwen4:latest', 'qwen4:latest', { efforts: [] }),
];

/** Each agent's default model as it lists it (OpenCode's is the viewer's, chosen per request). */
export const FIXTURE_MODELS: Record<ThreadAgent, { default_model: string; models: string[] }> = {
  claude: {
    default_model: 'claude-opus-5-5',
    models: FIXTURE_MODEL_OPTIONS.claude.map((m) => m.id),
  },
  codex: { default_model: 'gpt-6.1-sol', models: FIXTURE_MODEL_OPTIONS.codex.map((m) => m.id) },
  opencode: {
    default_model: 'anthropic/claude-opus-5-5',
    models: FIXTURE_MODEL_OPTIONS.opencode.map((m) => m.id),
  },
};

/** The pinned agents' versions the image catalog was listed from (`AgentOption.models_version`). */
export const FIXTURE_MODEL_VERSIONS: Record<ThreadAgent, string> = {
  claude: '2.1.304',
  codex: '0.163.0',
  opencode: '2.4.6',
};

/** Unix-style helper for tests: the creation time of a fixture thread. */
export const createdAt = (f: FixtureThread): string => at(f.createdMin);
export const minutesAgo = at;

/** When the offline runner of the picker last renewed its lease (fictional). */
export const RUNNER_LAST_SEEN = new Date(THREADS_BASE_TIME - 95 * MIN).toISOString();

/**
 * The runners a person may name in the New thread dialog and the defaults around them (OV4e,
 * `ThreadOptions.runners`, `default_runner`, `ProjectOption.default_runner`): the mockup's names
 * (`mockup/runners.js`) in every pickable state. `projectDefaults` is by project slug.
 */
export interface RunnerChoiceFixture {
  runners: RunnerOption[];
  instanceDefault: RunnerRef | null;
  projectDefaults: Record<string, RunnerRef>;
}

/** The capabilities of a runner whose machine image is current (threads-composer E6). */
const CAN = { guest_capabilities: ['start_from_v1'] };

/**
 * The managed local runner (ADR-0117): the composer shows it as *Worktree*. Not in the default
 * fixture; a test that needs it pushes it onto `mockThreads.runnerChoice.runners`.
 */
export const MANAGED_LOCAL_RUNNER: RunnerOption = {
  name: 'managed-local',
  kind: 'host',
  state: 'online',
  running: 0,
  max_running: 4,
  local: true,
  guest_capabilities: ['start_from_v1'],
};

export function fixtureRunnerChoice(): RunnerChoiceFixture {
  return {
    runners: [
      { name: 'lab-docker', kind: 'docker', state: 'online', running: 1, max_running: 4, ...CAN },
      { name: 'k8s-prod', kind: 'k8s', state: 'online', running: 2, max_running: 4, ...CAN },
      { name: 'mac-mini', kind: 'host', state: 'full', running: 2, max_running: 2, ...CAN },
      {
        name: 'build-box',
        kind: 'docker',
        state: 'offline',
        running: 0,
        max_running: null,
        last_seen: RUNNER_LAST_SEEN,
        ...CAN,
      },
      // Its machine image is older: no `start_from_v1` (threads-composer E6).
      {
        name: 'spare-vm',
        kind: 'docker',
        state: 'never_seen',
        running: 0,
        max_running: null,
        guest_capabilities: [],
      },
      { name: 'edge-arm', kind: 'docker', state: 'draining', running: 1, max_running: 2, ...CAN },
    ],
    instanceDefault: { name: 'lab-docker', state: 'online', allowed: true },
    projectDefaults: { halcyon: { name: 'k8s-prod', state: 'online', allowed: true } },
  };
}

/** The runner a waiting thread of `waitingOnRunner` is made to wait for. */
export interface WaitingRunner {
  name: string;
  state: RunnerOption['state'];
  running: number;
  max_running: number | null;
  last_seen?: string | null;
}

const WAIT_REASON: Partial<Record<RunnerOption['state'], 'runner_busy' | 'runner_offline'>> = {
  full: 'runner_busy',
  offline: 'runner_offline',
  never_seen: 'runner_offline',
};

/**
 * Makes `thread` wait for a runner (OV4e, "Continue on another runner"): `queued` with the runner
 * reason and `queue_runner` of the runner given (default: the full `mac-mini`). A `pinned` thread
 * has a sandbox, so a continue makes a new thread; an unpinned one has not started and is moved.
 * `branch` is the work branch of its repository (the dialog names it); `reason` overrides the
 * reason the runner's state gives. Used by tests and stories.
 */
export function waitingOnRunner(
  thread: Thread,
  options: { pinned?: boolean; branch?: string; runner?: WaitingRunner; reason?: string } = {},
): void {
  const runner: WaitingRunner = options.runner ?? {
    name: 'mac-mini',
    state: 'full',
    running: 2,
    max_running: 2,
  };
  thread.status = 'queued';
  thread.queue_reason = (options.reason ??
    WAIT_REASON[runner.state] ??
    'runner_unavailable') as never;
  thread.queue_runner = {
    name: runner.name,
    state: runner.state,
    running: runner.running,
    max_running: runner.max_running,
    last_seen: runner.last_seen ?? null,
  };
  thread.repos = [
    {
      repo: 'harness',
      branch: options.branch ?? `th-${thread.key.slice(3)}/fix`,
      base_branch: 'main',
      created_branch: true,
    },
  ];
  thread.sandbox =
    options.pinned === true
      ? {
          id: `th-${thread.key.slice(3)}`,
          state: 'suspended_cold',
          desired_state: 'running',
          generation: 1,
          attempt: 0,
          dirty: false,
        }
      : null;
}
