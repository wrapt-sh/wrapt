import { http, HttpResponse, type HttpHandler } from 'msw';
import type { Checklist, Experiment, ManualMetric, ResultSnapshot, Variant } from './ab-types';
import type { AbFixture } from './ab-fixtures';
import type { MockAb } from './ab';
import {
  authenticateUnsafe,
  expectedVersion,
  jsonBody,
  object,
  problem,
  versionConflict,
  etag,
} from './http';
import { isMockReviewer, mockReviewerGroup } from './ab-reviewers';
import { findMockUser } from './fixtures';
import { mockProduct } from './product-analytics';
import { readMockTask } from './tasks';

/*
 * The writes of `/api/v1/ab*` for `pnpm dev:mock` and the tests (DT10b B4): the draft lifecycle
 * (create, patch, plan, submit, approve, reject, start, stop), QA marks, decisions, extend and
 * re-plan, manual results, the A/A waiver and the small pickers the editors read (flags,
 * audiences). They mirror the server's rules the screens depend on: the checklist is computed
 * and never stored, only a reviewer approves, a rejection and an early decision need a reason.
 * Every write is also kept in `mockAb.writes` for the tests.
 */

const nowIso = (): string => new Date().toISOString();

const str = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined);
const num = (v: unknown): number | undefined =>
  typeof v === 'number' && Number.isFinite(v) ? v : undefined;

const invalid = (pointer: string, message: string) =>
  problem(422, 'validation_failed', message, {
    errors: [{ pointer, code: 'invalid', message }],
  });

const notFound = () => problem(404, 'not_found', 'Not found');

/** The hypothesis reads "if ... then|will ... because ..." (the server's rule). */
export function hypothesisOk(text: string): boolean {
  const words = text.toLowerCase().split(/[^a-z0-9]+/);
  let i = words.indexOf('if');
  if (i < 0) return false;
  i = words.findIndex((w, n) => n > i && (w === 'then' || w === 'will'));
  if (i < 0) return false;
  return words.findIndex((w, n) => n > i && w === 'because') > 0;
}

/** The launch checklist of an experiment, computed like the server's (never stored). */
export function computeChecklist(
  f: AbFixture,
  all: readonly AbFixture[],
  aa: MockAb['aa'],
): Checklist {
  const e = f.experiment;
  const items: Checklist['items'] = [];
  const push = (
    key: string,
    label: string,
    state: 'done' | 'missing' | 'warning',
    detail: string,
  ) => items.push({ key, label, state, detail });
  const ok = hypothesisOk(e.hypothesis);
  push(
    'hypothesis',
    'Hypothesis written',
    ok ? 'done' : 'missing',
    ok ? 'Reads as if ... then ... because ...' : 'Write it as: if ... then ... because ...',
  );
  const primaries = e.metrics.filter((m) => m.role === 'primary').length;
  const guards = e.metrics.filter((m) => m.role === 'guardrail').length;
  push(
    'metrics',
    'Primary metric and guardrail chosen',
    primaries !== 1 ? 'missing' : guards === 0 || guards > 2 ? 'warning' : 'done',
    primaries !== 1
      ? 'Choose exactly one primary metric.'
      : guards === 0
        ? 'No guardrail chosen.'
        : guards > 2
          ? `${String(guards)} guardrails; more than two dilute the decision.`
          : 'One primary metric and a guardrail.',
  );
  const planned = (e.planned_units_per_arm ?? 0) > 0 && Boolean(e.end_at);
  push(
    'plan',
    'Sample size and end date planned',
    planned ? 'done' : 'missing',
    planned ? 'Planned units per arm and an end date are set.' : 'Use the power calculator.',
  );
  const sum = e.variants.reduce((n, v) => n + v.weight, 0);
  const undescribed = e.variants.filter((v) => v.description.trim() === '' && v.preview_url === '');
  const variantsOk =
    e.variants.length >= 2 &&
    e.variants.length <= 4 &&
    Math.abs(sum - 1) < 1e-9 &&
    undescribed.length === 0;
  push(
    'variants',
    'Variants described',
    variantsOk ? 'done' : 'missing',
    e.variants.length < 2 || e.variants.length > 4
      ? 'Use 2 to 4 variants.'
      : Math.abs(sum - 1) >= 1e-9
        ? 'The weights must sum to 1.'
        : undescribed.length > 0
          ? `Describe variant ${undescribed.map((v) => v.key).join(', ')} or attach an asset.`
          : `${String(e.variants.length)} variants, each described.`,
  );
  const bound = Boolean(e.flag);
  push(
    'flag',
    'Feature flag bound',
    bound ? 'done' : 'missing',
    bound ? 'A flag delivers the variants.' : 'Bind the flag that delivers the variants.',
  );
  const unchecked = e.variants.filter((v) => !v.qa_checked_at);
  push(
    'qa',
    'Every variant QA-checked',
    unchecked.length === 0 && e.variants.length > 0 ? 'done' : 'missing',
    unchecked.length === 0
      ? 'Every variant was checked.'
      : `Check variant ${unchecked.map((v) => v.key).join(', ')} with its preview link.`,
  );
  const waiting = e.starts_after.filter((k) => {
    const other = all.find((x) => x.experiment.key === k)?.experiment;
    return other !== undefined && !['stopped', 'decided', 'archived'].includes(other.status);
  });
  push(
    'dependencies',
    waiting[0] ? `Waits until ${waiting[0]} concludes` : 'Dependencies satisfied',
    waiting.length === 0 ? 'done' : e.start_at ? 'warning' : 'missing',
    waiting.length === 0
      ? 'Nothing to wait for.'
      : e.start_at
        ? 'The start is scheduled after it.'
        : 'Schedule the start after it concludes.',
  );
  const overlaps = all
    .filter(
      (x) =>
        x.experiment.key !== e.key &&
        x.experiment.status === 'running' &&
        x.experiment.surface === e.surface &&
        x.experiment.property?.slug === e.property?.slug,
    )
    .map((x) => x.experiment.key);
  push(
    'overlap',
    'No overlapping test',
    e.overlap_ok || overlaps.length === 0 ? 'done' : 'missing',
    e.overlap_ok
      ? 'Overlap is accepted.'
      : overlaps.length === 0
        ? 'No other test runs on this property and surface.'
        : `${overlaps.join(', ')} runs on the same property and surface; accept the overlap or use a layer.`,
  );
  const slug = e.property?.slug;
  const aaState = slug ? aa[slug]?.status : undefined;
  push(
    'aa',
    'A/A test passed or waived',
    !slug ? 'missing' : aaState === 'passed' || aaState === 'waived' ? 'done' : 'missing',
    !slug
      ? 'Choose the analytics property.'
      : aaState === 'passed'
        ? 'The property passed an A/A test.'
        : aaState === 'waived'
          ? 'The A/A test was waived with a reason.'
          : `Run an A/A test on ${slug} or record a waiver.`,
  );
  if (e.price_change)
    push(
      'price_signoff',
      'Price change signed off',
      e.price_signoff_at ? 'done' : 'missing',
      e.price_signoff_at
        ? 'A reviewer signed off the price change.'
        : 'A reviewer must sign off the price change.',
    );
  return { items, ready: items.every((i) => i.state !== 'missing') };
}

// ---- manual results ------------------------------------------------------------------------

/** The normal CDF (Abramowitz and Stegun 7.1.26), for the mock's p-values. */
function phi(z: number): number {
  const t = 1 / (1 + 0.2316419 * Math.abs(z));
  const d = 0.3989423 * Math.exp((-z * z) / 2);
  const p =
    d * t * (0.3193815 + t * (-0.3565638 + t * (1.781478 + t * (-1.821256 + t * 1.330274))));
  return z > 0 ? 1 - p : p;
}

interface Moments {
  mean: number;
  variance: number;
}

/** Mean and per-unit variance of one entered arm; `undefined` when the arm is not valid. */
export function armMoments(a: ManualMetric['arms'][number]): Moments | undefined {
  if (a.units <= 0) return undefined;
  if (a.conversions != null) {
    if (a.conversions < 0 || a.conversions > a.units) return undefined;
    const p = a.conversions / a.units;
    return { mean: p, variance: p * (1 - p) };
  }
  if (a.sum != null && a.sum_sq != null) {
    const mean = a.sum / a.units;
    const variance = Math.max(0, a.sum_sq / a.units - mean * mean);
    return { mean, variance };
  }
  return undefined;
}

/** The snapshot the server computes from an entered table: lift and 95% interval against arm one. */
export function manualSnapshot(metrics: readonly ManualMetric[], n: number): ResultSnapshot {
  const out: ResultSnapshot['stats']['metrics'] = metrics.map((m) => {
    const moments = m.arms.map(armMoments);
    const control = moments[0];
    const first = m.arms[0];
    return {
      metric: m.metric,
      role: m.role,
      arms: m.arms.map((a, i) => ({
        variant_key: a.variant_key,
        units: a.units,
        mean: moments[i]?.mean ?? 0,
      })),
      comparisons: m.arms.slice(1).map((a, i) => {
        const other = moments[i + 1];
        if (!control || !other || !first || control.mean === 0)
          return { status: 'insufficient_data', variant_key: a.variant_key };
        const diff = other.mean - control.mean;
        const se = Math.sqrt(control.variance / first.units + other.variance / a.units);
        const z = se === 0 ? 0 : diff / se;
        const p = 2 * (1 - phi(Math.abs(z)));
        return {
          status: 'ok',
          variant_key: a.variant_key,
          absolute: diff,
          lift: diff / control.mean,
          ci_low: (diff - 1.96 * se) / control.mean,
          ci_high: (diff + 1.96 * se) / control.mean,
          p_value: p,
          verdict:
            p < 0.05
              ? diff > 0
                ? 'significant_positive'
                : 'significant_negative'
              : 'inconclusive',
        };
      }),
    };
  });
  const primary = out.find((m) => m.role === 'primary');
  const cmp = primary?.comparisons.find((c) => c.status === 'ok');
  return {
    computed_at: nowIso(),
    decision_grade: false,
    id: `0192f3a0-0000-7000-8000-0000000b${String(n).padStart(4, '0')}`,
    kind: 'manual',
    phase: 1,
    stats: {
      label: 'Manual results',
      metrics: out,
      primary:
        primary && cmp && cmp.lift != null && cmp.ci_low != null && cmp.ci_high != null
          ? {
              ci_high: cmp.ci_high,
              ci_low: cmp.ci_low,
              lift: cmp.lift,
              metric: primary.metric,
              p_value: cmp.p_value ?? 1,
              variant_key: cmp.variant_key,
              verdict: cmp.verdict ?? 'inconclusive',
            }
          : null,
    },
  };
}

// ---- handlers -------------------------------------------------------------------------------

export function abWriteHandlers(mockAb: MockAb): HttpHandler[] {
  const find = (key: string): AbFixture | undefined =>
    mockAb.fixtures.find((f) => f.experiment.key === key.toUpperCase());

  const person = (userId: string) => {
    const u = findMockUser(userId)?.user;
    return { id: userId, name: u?.display_name ?? 'Unknown' };
  };

  /** Re-reads the checklist of a draft after any change, and bumps the version. */
  const touch = (f: AbFixture): void => {
    f.experiment.version += 1;
    f.experiment.updated_at = nowIso();
    if (f.experiment.status === 'draft' || f.experiment.status === 'review')
      f.checklist = computeChecklist(f, mockAb.fixtures, mockAb.aa);
  };

  interface Ctx {
    f: AbFixture;
    body: Record<string, unknown>;
    userId: string;
    admin: boolean;
  }

  /** The shared frame of a write on one experiment: auth, existence, body, `If-Match`, the log. */
  const act = async (
    request: Request,
    key: string,
    opts: { body: boolean; versioned: boolean },
    run: (c: Ctx) => Response,
  ): Promise<Response> => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const mock = findMockUser(auth.user.user.id);
    if (mock?.role === 'guest') return notFound();
    const f = find(key);
    if (!f) return notFound();
    let body: Record<string, unknown> = {};
    if (opts.body) {
      const parsed = await jsonBody(request.clone());
      if (parsed instanceof Response) return parsed;
      body = parsed;
    }
    mockAb.writes.push({
      method: request.method,
      path: new URL(request.url).pathname,
      body: opts.body ? body : undefined,
      ifMatch: request.headers.get('If-Match'),
    });
    if (opts.versioned) {
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected !== undefined && expected !== f.experiment.version)
        return versionConflict(f.experiment);
    }
    return run({
      f,
      body,
      userId: auth.user.user.id,
      admin: isMockReviewer(mockAb.reviewers, auth.user.user.id),
    });
  };

  const ok = (e: Experiment) =>
    HttpResponse.json(e, { headers: { ...etag(e.version), 'Cache-Control': 'no-store' } });
  const wrongState = (what: string) => problem(409, 'invalid_state', what);

  const variantsFrom = (e: Experiment, raw: unknown[]): Variant[] =>
    raw.filter(object).map((v, i) => {
      const k = str(v['key']) ?? String.fromCharCode(65 + i);
      const old = e.variants.find((x) => x.key === k);
      return {
        description: str(v['description']) ?? old?.description ?? '',
        id:
          old?.id ??
          `0192f3a0-0000-7000-8000-0000000d${String(e.number * 10 + i).padStart(4, '0')}`,
        is_control: k === 'A',
        key: k,
        name: str(v['name']) ?? old?.name ?? k,
        preview_url: old?.preview_url ?? '',
        qa_checked_at: old?.qa_checked_at ?? null,
        weight: num(v['weight']) ?? old?.weight ?? 0.5,
        ...(old?.flag_value === undefined ? {} : { flag_value: old.flag_value }),
      };
    });

  const metricsFrom = (raw: unknown[], previous: Experiment['metrics']): Experiment['metrics'] =>
    raw.filter(object).map((m, i) => {
      const key = str(m['key']);
      const name =
        str(m['name']) ??
        mockProduct.metrics.find((x) => x.key === key)?.name ??
        previous.find((x) => x.key === key)?.name ??
        key ??
        'Metric';
      const role = (str(m['role']) ?? 'secondary') as Experiment['metrics'][number]['role'];
      const margin = num(m['ni_margin']);
      const version = num(m['version']);
      return {
        direction: role === 'guardrail' ? 'decrease' : 'increase',
        free_text: key === undefined,
        id: `0192f3a0-0000-7000-8000-0000000e${String(i).padStart(4, '0')}`,
        key: key ?? null,
        name,
        ...(margin === undefined ? {} : { ni_margin: margin }),
        role,
        ...(version === undefined ? {} : { version }),
      };
    });

  const propertyOf = (slug: string | null | undefined, prior: Experiment['property']) => {
    if (slug == null) return null;
    if (prior?.slug === slug) return prior;
    const known = mockAb.fixtures.find((x) => x.experiment.property?.slug === slug)?.experiment
      .property;
    return known ?? { id: 0, slug, name: slug };
  };

  return [
    http.get('/api/v1/ab/audiences', () => HttpResponse.json({ items: [], next_cursor: null })),

    http.get('/api/v1/ab/properties/:property/aa', ({ params }) => {
      const slug = String(params['property']);
      const state = mockAb.aa[slug];
      return HttpResponse.json({
        property: slug,
        status: state?.status ?? 'none',
        ...(state?.waiver_reason ? { waiver_reason: state.waiver_reason } : {}),
      });
    }),

    http.patch('/api/v1/ab/properties/:property/aa', async ({ request, params }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      const slug = String(params['property']);
      const status = str(body['status']);
      if (status !== 'waived' && status !== 'passed' && status !== 'none' && status !== 'running')
        return invalid('/status', 'Use none, running, passed or waived.');
      const reason = str(body['reason'])?.trim();
      if (status === 'waived' && !reason) return invalid('/reason', 'A waiver needs a reason.');
      mockAb.writes.push({
        method: 'PATCH',
        path: new URL(request.url).pathname,
        body,
        ifMatch: null,
      });
      mockAb.aa[slug] = { status, ...(reason ? { waiver_reason: reason } : {}) };
      for (const f of mockAb.fixtures)
        if (
          f.experiment.property?.slug === slug &&
          ['draft', 'review'].includes(f.experiment.status)
        )
          f.checklist = computeChecklist(f, mockAb.fixtures, mockAb.aa);
      return HttpResponse.json({
        property: slug,
        status,
        ...(reason ? { waiver_reason: reason } : {}),
      });
    }),

    http.post('/api/v1/ab', async ({ request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      if (findMockUser(auth.user.user.id)?.role === 'guest') return notFound();
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      mockAb.writes.push({ method: 'POST', path: '/api/v1/ab', body, ifMatch: null });
      const title = str(body['title'])?.trim() ?? '';
      if (title === '' || title.length > 200)
        return invalid('/title', 'The name is 1 to 200 characters.');
      const originKey = str(body['origin_task']);
      if (!originKey)
        return invalid(
          '/origin_task',
          'Pick the task where this test was proposed. Every test needs one.',
        );
      const known = mockAb.fixtures.find((f) => f.experiment.origin_task.key === originKey)
        ?.experiment.origin_task;
      const task = readMockTask(originKey);
      const origin =
        known ?? (task ? { key: task.key, title: task.title, status: task.status } : undefined);
      if (!origin) return invalid('/origin_task', 'That task does not exist.');
      const number = Math.max(0, ...mockAb.fixtures.map((f) => f.experiment.number)) + 1;
      const manual = body['results_mode'] === 'manual';
      const surface = body['surface'] === 'product' ? 'product' : 'web';
      const e: Experiment = {
        ai_drafted: false,
        alpha: num(body['alpha']) ?? 0.05,
        analysis_mode: 'fixed',
        auto_stop_on_breach: false,
        coverage: num(body['coverage']) ?? 1,
        created_at: nowIso(),
        cuped: false,
        environment: 'production',
        hypothesis: str(body['hypothesis'])?.trim() ?? '',
        id: `0192f3a0-0000-7000-8000-0000000f${String(number).padStart(4, '0')}`,
        key: `AB-${String(number)}`,
        links: [],
        max_duration_days: num(body['max_duration_days']) ?? 42,
        metrics: metricsFrom(
          Array.isArray(body['metrics']) ? (body['metrics'] as unknown[]) : [],
          [],
        ),
        number,
        origin_task: origin,
        overlap_ok: false,
        owner: person(auth.user.user.id),
        phase: 1,
        planned_units_per_arm: null,
        power: num(body['power']) ?? 0.8,
        price_change: false,
        property: propertyOf(str(body['property']), null),
        results_mode: manual ? 'manual' : 'automatic',
        starts_after: [],
        status: 'draft',
        sticky_bucketing: true,
        surface,
        title,
        unit_type: surface === 'web' ? 'visitor' : 'user',
        updated_at: nowIso(),
        url: `/ab/AB-${String(number)}`,
        variants: [],
        version: 1,
      };
      e.variants = variantsFrom(
        e,
        Array.isArray(body['variants']) && body['variants'].length > 0
          ? (body['variants'] as unknown[])
          : [
              { key: 'A', name: 'Control', weight: 0.5 },
              { key: 'B', name: 'Variant', weight: 0.5 },
            ],
      );
      const f: AbFixture = {
        experiment: e,
        results: { alerts: [], series: [], snapshots: [] },
        checklist: { items: [], ready: false },
      };
      mockAb.fixtures.unshift(f);
      f.checklist = computeChecklist(f, mockAb.fixtures, mockAb.aa);
      return HttpResponse.json(e, {
        status: 201,
        headers: { ...etag(e.version), Location: e.url },
      });
    }),

    http.post('/api/v1/ab\\:plan', async ({ request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const body = await jsonBody(request.clone());
      if (body instanceof Response) return body;
      mockAb.writes.push({ method: 'POST', path: '/api/v1/ab:plan', body, ifMatch: null });
      // The catalog fills what the caller left out (the server reads the last 28 days).
      const catalog = body['metric'] !== undefined;
      const kind = str(body['metric_type']) ?? (catalog ? 'conversion' : undefined);
      if (kind !== 'conversion' && kind !== 'mean')
        return invalid('/metric_type', 'Say whether the metric is a conversion or a mean.');
      const baseline =
        num(body['baseline']) ?? (catalog ? (kind === 'mean' ? 12.4 : 0.05) : undefined);
      const variance = num(body['variance']) ?? (catalog && kind === 'mean' ? 85 : undefined);
      const mde = num(body['mde_rel']);
      if (baseline === undefined) return invalid('/baseline', "Give the control's baseline.");
      if (kind === 'conversion' && (baseline <= 0 || baseline >= 1))
        return invalid('/baseline', 'A conversion baseline is above 0 and below 1.');
      if (kind === 'mean' && (variance === undefined || variance <= 0 || baseline === 0))
        return invalid(
          '/variance',
          'A mean metric needs its per-unit variance, and a mean above 0.',
        );
      if (mde === undefined || mde <= 0)
        return invalid('/mde_rel', 'The smallest lift is above 0.');
      const arms = Math.min(4, Math.max(2, num(body['arms']) ?? 2));
      const alpha = num(body['alpha']) ?? 0.05;
      const power = num(body['power']) ?? 0.8;
      // 16 p(1-p) / delta^2 is the classic rule of thumb for 80% power at alpha 0.05.
      const delta = baseline * mde;
      const spread = kind === 'mean' ? (variance ?? 1) : baseline * (1 - baseline);
      const perArm = Math.ceil((16 * spread) / (delta * delta));
      const perDay = num(body['eligible_units_per_day']) ?? (catalog ? 400 : undefined);
      const days = perDay ? Math.max(7, Math.ceil((perArm * arms) / perDay / 7) * 7) : null;
      const maxDays = 42;
      let appliedTo: string | undefined;
      const key = str(body['experiment']);
      if (key) {
        const f = find(key);
        if (!f) return notFound();
        if (!['draft', 'review'].includes(f.experiment.status))
          return wrongState('Only a draft can be planned.');
        f.experiment.planned_units_per_arm = perArm;
        f.experiment.mde_rel = mde;
        f.experiment.alpha = alpha;
        f.experiment.power = power;
        if (days !== null)
          f.experiment.end_at = new Date(Date.now() + days * 86_400_000).toISOString();
        touch(f);
        appliedTo = f.experiment.key;
      }
      return HttpResponse.json({
        alpha,
        alpha_adjusted: alpha / (arms - 1),
        ...(appliedTo ? { applied_to: appliedTo } : {}),
        duration_days: days,
        exceeds_max_duration: days !== null && days > maxDays,
        max_duration_days: maxDays,
        mde_relative: mde,
        power,
        total_units: perArm * arms,
        units_per_arm: Array.from({ length: arms }, () => perArm),
        warning:
          days === null
            ? 'Add the eligible units per day to estimate the duration.'
            : days > maxDays
              ? `This takes ${String(days / 7)} weeks, longer than the ${String(maxDays / 7)} week limit.`
              : null,
        weeks: days === null ? null : days / 7,
      });
    }),

    http.patch('/api/v1/ab/:key', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: true }, ({ f, body, admin }) => {
        const e = f.experiment;
        if ('price_signoff' in body && !admin)
          return problem(403, 'forbidden', 'Only a reviewer signs off a price change.', {
            detail: 'Only a reviewer signs off a price change.',
          });
        const planning = e.status === 'draft' || e.status === 'review';
        const STRUCTURE = [
          'surface',
          'unit_type',
          'variants',
          'metrics',
          'planned_units_per_arm',
          'flag',
          'new_flag',
          'property',
        ];
        if (!planning && STRUCTURE.some((k) => k in body))
          return wrongState(
            'The structure of a test changes only while it is a draft or in review.',
          );
        if ('title' in body) {
          const title = str(body['title'])?.trim() ?? '';
          if (title === '' || title.length > 200)
            return invalid('/title', 'The name is 1 to 200 characters.');
          e.title = title;
        }
        if ('hypothesis' in body) e.hypothesis = str(body['hypothesis'])?.trim() ?? '';
        if ('surface' in body && (body['surface'] === 'web' || body['surface'] === 'product'))
          e.surface = body['surface'];
        if ('property' in body)
          e.property = propertyOf(body['property'] as string | null, e.property);
        const coverage = num(body['coverage']);
        if (coverage !== undefined) {
          if (coverage <= 0 || coverage > 1)
            return invalid('/coverage', 'Coverage is above 0 and up to 100%.');
          e.coverage = coverage;
        }
        if ('audience_id' in body) {
          if (body['audience_id'] === null) delete e.audience_id;
          else e.audience_id = str(body['audience_id']) as never;
        }
        for (const k of [
          'alpha',
          'power',
          'mde_rel',
          'max_duration_days',
          'planned_units_per_arm',
        ] as const) {
          const v = num(body[k]);
          if (v !== undefined) (e as unknown as Record<string, unknown>)[k] = v;
        }
        if ('end_at' in body) {
          if (body['end_at'] === null) delete e.end_at;
          else e.end_at = str(body['end_at']) as never;
        }
        if ('start_at' in body) {
          if (body['start_at'] === null) delete e.start_at;
          else e.start_at = str(body['start_at']) as never;
        }
        if (Array.isArray(body['starts_after']))
          e.starts_after = (body['starts_after'] as unknown[]).filter(
            (x): x is string => typeof x === 'string',
          );
        if (typeof body['overlap_ok'] === 'boolean') e.overlap_ok = body['overlap_ok'];
        if (typeof body['price_change'] === 'boolean') {
          e.price_change = body['price_change'];
          if (!e.price_change) delete e.price_signoff_at;
        }
        if (body['price_signoff'] === true) e.price_signoff_at = nowIso();
        if (Array.isArray(body['variants'])) {
          const next = variantsFrom(e, body['variants'] as unknown[]);
          if (next.length < 2 || next.length > 4)
            return invalid('/variants', 'Use 2 to 4 variants.');
          e.variants = next;
        }
        if (Array.isArray(body['metrics'])) {
          const next = metricsFrom(body['metrics'] as unknown[], e.metrics);
          if (next.filter((m) => m.role === 'primary').length > 1)
            return invalid('/metrics', 'Choose exactly one primary metric.');
          if (next.filter((m) => m.role === 'guardrail').length > 2)
            return invalid('/metrics', 'Choose at most two guardrails.');
          e.metrics = next;
        }
        const flag = str(body['flag']);
        if (flag !== undefined) {
          const found = mockAb.flags.find((x) => x.flag.key === flag || x.flag.slug === flag);
          if (!found) return invalid('/flag', 'That flag does not exist.');
          e.flag = found.flag.key;
        }
        if (object(body['new_flag'])) {
          const k = str(body['new_flag']['key'])?.trim();
          if (!k) return invalid('/new_flag/key', 'Name the new flag.');
          e.flag = `FF-${String(mockAb.flags.length + 100 + e.number)}`;
        }
        if (object(body['flag_values']))
          for (const v of e.variants) {
            const value = body['flag_values'][v.key];
            if (value !== undefined) v.flag_value = value;
          }
        touch(f);
        return ok(e);
      }),
    ),

    http.post('/api/v1/ab/:key\\:submit', ({ request, params }) =>
      act(request, String(params['key']), { body: false, versioned: true }, ({ f }) => {
        if (f.experiment.status !== 'draft')
          return wrongState('Only a draft is submitted for review.');
        const missing = f.checklist.items.filter((i) => i.state === 'missing');
        if (missing.length > 0)
          return problem(422, 'validation_failed', 'The checklist is not complete.', {
            errors: missing.map((i) => ({
              pointer: `/checklist/${i.key}`,
              code: 'checklist_missing',
              message: i.label,
            })),
          });
        f.experiment.status = 'review';
        f.experiment.review_state = 'pending';
        delete f.experiment.rejection_reason;
        touch(f);
        return ok(f.experiment);
      }),
    ),

    http.post('/api/v1/ab/:key\\:approve', ({ request, params }) =>
      act(
        request,
        String(params['key']),
        { body: false, versioned: true },
        ({ f, admin, userId }) => {
          const e = f.experiment;
          if (f.experiment.owner.id === userId) {
            if (mockReviewerGroup(mockAb.reviewers).length >= 2)
              return problem(403, 'forbidden', 'Another reviewer has to approve this launch.', {
                detail: 'Another reviewer has to approve this launch.',
              });
          } else if (!admin)
            return problem(403, 'forbidden', 'Only a reviewer approves a launch.', {
              detail: 'Only a reviewer approves a launch.',
            });
          if (e.status !== 'review' || e.review_state !== 'pending')
            return wrongState('Only an experiment waiting for review is approved.');
          e.review_state = 'approved';
          e.approved_by = userId;
          e.approved_at = nowIso();
          touch(f);
          return ok(e);
        },
      ),
    ),

    http.post('/api/v1/ab/:key\\:reject', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: true }, ({ f, body, admin }) => {
        const e = f.experiment;
        if (!admin)
          return problem(403, 'forbidden', 'Only a reviewer rejects a launch.', {
            detail: 'Only a reviewer rejects a launch.',
          });
        if (e.status !== 'review') return wrongState('Only an experiment in review is rejected.');
        const reason = str(body['reason'])?.trim();
        if (!reason) return invalid('/reason', 'Say why it goes back to draft.');
        e.status = 'draft';
        e.review_state = 'rejected';
        e.rejection_reason = reason;
        touch(f);
        return ok(e);
      }),
    ),

    http.post('/api/v1/ab/:key\\:start', ({ request, params }) =>
      act(request, String(params['key']), { body: false, versioned: true }, ({ f }) => {
        const e = f.experiment;
        if (e.status !== 'review' || e.review_state !== 'approved')
          return wrongState('Only an approved experiment starts.');
        if (!f.checklist.ready) return wrongState('The checklist is not complete.');
        e.status = 'running';
        e.started_at = nowIso();
        e.start_at = e.started_at;
        touch(f);
        return ok(e);
      }),
    ),

    http.post('/api/v1/ab/:key\\:stop', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: true }, ({ f, body }) => {
        const e = f.experiment;
        if (e.status !== 'running') return wrongState('Only a running experiment stops.');
        const reason = str(body['reason']);
        if (
          !['reached_plan', 'end_date', 'guardrail', 'srm', 'invalid', 'business'].includes(
            reason ?? '',
          )
        )
          return invalid('/reason', 'Choose why the test stops.');
        e.status = 'stopped';
        e.stopped_at = nowIso();
        e.stop_reason = reason as never;
        if (str(body['text'])) e.stopped_reason_text = str(body['text']) ?? null;
        touch(f);
        return ok(e);
      }),
    ),

    http.post('/api/v1/ab/:key\\:qa', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: true }, ({ f, body }) => {
        const v = f.experiment.variants.find((x) => x.key === str(body['variant_key']));
        if (!v) return invalid('/variant_key', 'That variant does not exist.');
        v.qa_checked_at = body['checked'] === true ? nowIso() : null;
        v.preview_url =
          v.preview_url ||
          `https://preview.example/${f.experiment.key.toLowerCase()}/${v.key.toLowerCase()}`;
        touch(f);
        return ok(f.experiment);
      }),
    ),

    http.post('/api/v1/ab/:key\\:decide', ({ request, params }) =>
      act(
        request,
        String(params['key']),
        { body: true, versioned: true },
        ({ f, body, userId }) => {
          const e = f.experiment;
          if (!(e.status === 'running' || (e.status === 'stopped' && !e.decision)))
            return wrongState('Only a running or stopped experiment is decided.');
          const outcome = str(body['outcome']);
          if (outcome !== 'ship' && outcome !== 'rollback' && outcome !== 'iterate')
            return invalid('/outcome', 'Choose ship, roll back or iterate.');
          const rationale = str(body['rationale'])?.trim();
          if (!rationale) return invalid('/rationale', 'Write why, in a sentence.');
          const variant = str(body['variant_key']);
          if (outcome === 'ship' && !e.variants.some((v) => v.key === variant && !v.is_control))
            return invalid('/variant_key', 'Choose the variant to ship.');
          const shown = f.results.snapshots.some((s) => s.decision_grade);
          const early = !shown;
          const reason = str(body['early_decision_reason'])?.trim();
          if (early && !reason)
            return invalid(
              '/early_decision_reason',
              'The result is not decision-grade yet: say why you decide now.',
            );
          const decision = {
            decided_at: nowIso(),
            decided_by: person(userId),
            id: `0192f3a0-0000-7000-8000-0000000a${String(e.number).padStart(4, '0')}`,
            outcome,
            rationale,
            replanned_after_view: false,
            ...(outcome === 'ship' && variant ? { variant_key: variant } : {}),
            ...(early && reason ? { early_decision_reason: reason } : {}),
            ...(str(body['meeting_ref']) ? { meeting_ref: str(body['meeting_ref']) } : {}),
          };
          e.decision = decision as never;
          e.status = 'decided';
          touch(f);
          return HttpResponse.json({ decision, experiment: e, tasks: [] });
        },
      ),
    ),

    http.post('/api/v1/ab/:key\\:iterate', ({ request, params }) =>
      act(
        request,
        String(params['key']),
        { body: true, versioned: false },
        ({ f, body, userId }) => {
          const old = f.experiment;
          if (old.status !== 'decided') return wrongState('Only a decided experiment is iterated.');
          const title = str(body['title'])?.trim() || `${old.title} (iteration)`;
          const number = Math.max(0, ...mockAb.fixtures.map((x) => x.experiment.number)) + 1;
          const e: Experiment = {
            ...structuredClone(old),
            id: `0192f3a0-0000-7000-8000-0000000f${String(number).padStart(4, '0')}`,
            key: `AB-${String(number)}`,
            number,
            title,
            status: 'draft',
            version: 1,
            phase: 1,
            owner: person(userId),
            created_at: nowIso(),
            updated_at: nowIso(),
            url: `/ab/AB-${String(number)}`,
            links: [{ direction: 'out', key: old.key, kind: 'iterates', title: old.title }],
            planned_units_per_arm: null,
            review_state: null,
          };
          delete e.decision;
          delete e.started_at;
          delete e.start_at;
          delete e.end_at;
          delete e.stopped_at;
          delete e.rejection_reason;
          delete e.approved_by;
          delete e.approved_at;
          delete e.price_signoff_at;
          e.variants = e.variants.map((v) => ({ ...v, qa_checked_at: null }) as never);
          const draft: AbFixture = {
            experiment: e,
            results: { alerts: [], series: [], snapshots: [] },
            checklist: { items: [], ready: false },
          };
          mockAb.fixtures.unshift(draft);
          draft.checklist = computeChecklist(draft, mockAb.fixtures, mockAb.aa);
          old.links = [
            ...old.links,
            { direction: 'in', key: e.key, kind: 'iterates', title: e.title },
          ];
          return HttpResponse.json(e, {
            status: 201,
            headers: { ...etag(e.version), Location: e.url },
          });
        },
      ),
    ),

    http.post('/api/v1/ab/:key\\:extend', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: true }, ({ f, body }) => {
        const e = f.experiment;
        if (e.status !== 'running') return wrongState('Only a running experiment is extended.');
        const endAt = str(body['end_at']);
        if (!endAt || Number.isNaN(Date.parse(endAt)))
          return invalid('/end_at', 'Pick the new end date.');
        if (!str(body['reason'])?.trim()) return invalid('/reason', 'Say why you extend it.');
        e.end_at = endAt;
        touch(f);
        return ok(e);
      }),
    ),

    http.post('/api/v1/ab/:key\\:replan', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: true }, ({ f, body }) => {
        const e = f.experiment;
        if (e.status !== 'running') return wrongState('Only a running experiment is re-planned.');
        const units = num(body['planned_units_per_arm']);
        if (units === undefined || !Number.isInteger(units) || units <= 0)
          return invalid('/planned_units_per_arm', 'Plan a whole number of units above 0.');
        if (!str(body['reason'])?.trim()) return invalid('/reason', 'Say why you re-plan it.');
        e.planned_units_per_arm = units;
        touch(f);
        return ok(e);
      }),
    ),

    http.patch('/api/v1/ab/:key/manual-results', ({ request, params }) =>
      act(request, String(params['key']), { body: true, versioned: false }, ({ f, body }) => {
        const e = f.experiment;
        if (!(e.status === 'stopped' || e.results_mode === 'manual'))
          return wrongState('Results are entered by hand only on a stopped or manual test.');
        const metrics = Array.isArray(body['metrics']) ? (body['metrics'] as ManualMetric[]) : [];
        if (metrics.length === 0) return invalid('/metrics', 'Enter at least the primary metric.');
        for (const [i, m] of metrics.entries())
          for (const [j, a] of m.arms.entries())
            if (armMoments(a) === undefined)
              return invalid(
                `/metrics/${String(i)}/arms/${String(j)}`,
                `Arm ${a.variant_key} has invalid numbers.`,
              );
        const snapshot = manualSnapshot(metrics, f.results.snapshots.length + 1);
        f.results.snapshots.push(snapshot);
        touch(f);
        return HttpResponse.json(snapshot);
      }),
    ),
  ];
}
