import type {
  CompanyDetail,
  CompanyPerson,
  CompanyRef,
  CompanyVisitRow,
  CompanyVisits,
  VisitorSession,
  VisitorView,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { mockCrmCompanyByDomain, mockCrmPersonKey } from './crm';
import { authenticate, problem, roleOf } from './http';

/*
 * `GET /api/v1/web/properties/{property}/companies`, `.../companies/{company}` and
 * `.../visitors/{person_id}` for `pnpm dev:mock` and the tests (DT5c D12). The rows are the
 * mockup's companies (fictional, `.example` domains); a row's CRM company is read live from the
 * CRM mock by its domain, so "Add to CRM" (a `POST /api/v1/companies`) turns the row into a chip
 * on the next read. `mockCompanies.pii` stands for the viewer holding `dc:analytics.pii`.
 */

interface Seed {
  domain: string;
  name: string;
  people: number;
  pageviews: number;
  sessions: number;
  pages: [string, number][];
  /** 0 = now, otherwise whole days ago (the screen shows Today, Yesterday or the date). */
  daysAgo: number;
  identified_by: string[];
  signal: 'pricing_views' | 'intent_pages' | null;
}

const SEEDS: readonly Seed[] = [
  {
    domain: 'kestrel-robotics.example',
    name: 'Kestrel Robotics',
    people: 3,
    pageviews: 11,
    sessions: 5,
    pages: [
      ['/pricing', 3],
      ['/docs/quickstart', 1],
    ],
    daysAgo: 0,
    identified_by: ['identified', 'account'],
    signal: 'pricing_views',
  },
  {
    domain: 'larkspur.example',
    name: 'Larkspur Bank',
    people: 4,
    pageviews: 11,
    sessions: 6,
    pages: [
      ['/security', 1],
      ['/docs/sso', 1],
    ],
    daysAgo: 0,
    identified_by: ['identified'],
    signal: null,
  },
  {
    domain: 'brightline.example',
    name: 'Brightline Health',
    people: 2,
    pageviews: 6,
    sessions: 3,
    pages: [
      ['/security', 1],
      ['/pricing', 1],
    ],
    daysAgo: 1,
    identified_by: ['account'],
    signal: 'intent_pages',
  },
  {
    domain: 'halcyonpay.example',
    name: 'Halcyon Pay',
    people: 2,
    pageviews: 5,
    sessions: 2,
    pages: [
      ['/security', 1],
      ['/docs/codex', 1],
    ],
    daysAgo: 1,
    identified_by: ['identified'],
    signal: 'intent_pages',
  },
  {
    domain: 'northwind-logistics.example',
    name: 'Northwind Logistics',
    people: 5,
    pageviews: 14,
    sessions: 7,
    pages: [
      ['/docs', 1],
      ['/changelog', 1],
    ],
    daysAgo: 0,
    identified_by: ['identified', 'account'],
    signal: null,
  },
  {
    domain: 'vantage-grid.example',
    name: 'Vantage Grid',
    people: 3,
    pageviews: 9,
    sessions: 4,
    pages: [
      ['/pricing', 1],
      ['/pilot', 1],
      ['/docs/quickstart', 1],
    ],
    daysAgo: 0,
    identified_by: ['identified'],
    signal: 'pricing_views',
  },
  {
    domain: 'copperline.example',
    name: 'Copperline Systems',
    people: 1,
    pageviews: 4,
    sessions: 2,
    pages: [
      ['/blog/why-reports-go-stale', 1],
      ['/pricing', 1],
    ],
    daysAgo: 12,
    identified_by: ['identified'],
    signal: null,
  },
];

const PEOPLE: Record<string, { name: string | null; email: string | null; id: string }[]> = {
  'kestrel-robotics.example': [
    {
      id: '0192f3a0-0000-7000-8000-00000000e001',
      name: 'Jonas Weber',
      email: 'jonas@kestrel-robotics.example',
    },
    {
      id: '0192f3a0-0000-7000-8000-00000000e002',
      name: null,
      email: 'dana@kestrel-robotics.example',
    },
    {
      id: '0192f3a0-0000-7000-8000-00000000e003',
      name: 'Ines Carvalho',
      email: 'ines@kestrel-robotics.example',
    },
  ],
  'vantage-grid.example': [
    {
      id: '0192f3a0-0000-7000-8000-00000000e011',
      name: 'Priya Natarajan',
      email: 'priya@vantage-grid.example',
    },
    {
      id: '0192f3a0-0000-7000-8000-00000000e012',
      name: 'Tomas Berg',
      email: 'tomas@vantage-grid.example',
    },
  ],
};

export interface MockCompanies {
  /** The viewer holds `dc:analytics.pii`: the people and the visitor view are served. */
  pii: boolean;
  /** Answer every companies read with a 500 (the error state). */
  failing: boolean;
  /** Rows of CRM companies the viewer cannot read; only their number is returned. */
  hidden: number;
}

export const mockCompanies: MockCompanies = { pii: true, failing: false, hidden: 0 };

export function resetMockCompanies(): void {
  mockCompanies.pii = true;
  mockCompanies.failing = false;
  mockCompanies.hidden = 0;
}

const TZ = 'Europe/Berlin';

function dayIn(date: Date): string {
  return new Intl.DateTimeFormat('en-CA', { timeZone: TZ }).format(date);
}

/** A moment `daysAgo` days back: now for 0, else noon-ish on that local day. */
function seenAt(daysAgo: number): string {
  const now = new Date();
  if (daysAgo === 0) return new Date(now.getTime() - 60_000).toISOString();
  const day = dayIn(new Date(now.getTime() - daysAgo * 86_400_000));
  return `${day}T10:00:00Z`;
}

function crmRef(domain: string): CompanyRef | null {
  return mockCrmCompanyByDomain(domain);
}

function rowOf(seed: Seed): CompanyVisitRow {
  const ref = crmRef(seed.domain);
  const last = seenAt(seed.daysAgo);
  return {
    company: ref ?? null,
    domain: seed.domain,
    people: seed.people,
    pageviews: seed.pageviews,
    sessions: seed.sessions,
    top_pages: seed.pages.map(([path, views]) => ({ path, views })),
    last_seen: last,
    identified_by: seed.identified_by,
    buying_signal: seed.signal === null ? null : { at: last, rule: seed.signal },
  };
}

const range = () => {
  const to = dayIn(new Date());
  return { days: 7, from: dayIn(new Date(Date.now() - 6 * 86_400_000)), to };
};

function guard(): Response | undefined {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'guest' ? problem(404, 'not_found', 'Not found') : undefined;
}

function personOf(
  p: { id: string; name: string | null; email: string | null },
  i: number,
): CompanyPerson {
  return {
    person_id: p.id,
    name: p.name,
    email: p.email,
    crm_person_key: p.email ? mockCrmPersonKey(p.email) : null,
    sessions: 3 - Math.min(i, 2),
    last_seen: seenAt(i === 0 ? 0 : 1),
  };
}

function sessionsOf(p: { id: string }, ref: CompanyRef | null): VisitorSession[] {
  const mk = (
    n: number,
    at: string,
    channel: string,
    source: string,
    entry: string,
  ): VisitorSession => ({
    channel,
    click_id_type: '',
    company: ref,
    company_hidden: false,
    company_source: 'identified',
    ended_at: at,
    entry_path: entry,
    events: [{ at, event: 'cta_click', path: entry }],
    goals: n === 1 ? ['signed_up_team'] : [],
    pages: [
      { at, path: entry },
      { at, path: '/pricing' },
    ],
    pageviews: 2,
    person_id: p.id,
    property: 'acme-site',
    referrer_domain: source === 'google' ? 'google.example' : '',
    session_key: `${p.id.slice(-4)}-${String(n)}`,
    started_at: at,
    utm_campaign: '',
    utm_medium: channel === 'Paid search' ? 'cpc' : '',
    utm_source: source,
  });
  return [
    mk(1, seenAt(0), 'Direct', '', '/pricing'),
    mk(2, seenAt(3), 'Organic search', 'google', '/docs/quickstart'),
  ];
}

export function companyHandlers(
  known: (slug: string) => boolean,
  hasData: (slug: string) => boolean,
): HttpHandler[] {
  const root = '/api/v1/web/properties/:property';
  return [
    http.get<{ property: string }>(`${root}/companies`, ({ request, params }) => {
      const denied = guard();
      if (denied) return denied;
      if (!known(params.property)) return problem(404, 'not_found', 'Not found');
      if (mockCompanies.failing) return problem(500, 'internal', 'Something went wrong');
      const q = new URL(request.url).searchParams;
      const by = q.get('identified_by');
      const crm = q.get('crm');
      let rows = hasData(params.property) ? SEEDS.map(rowOf) : [];
      if (by) rows = rows.filter((r) => r.identified_by.includes(by));
      if (crm === 'in') rows = rows.filter((r) => r.company);
      if (crm === 'out') rows = rows.filter((r) => !r.company);
      rows.sort((a, b) => b.people - a.people || b.pageviews - a.pageviews);
      const body: CompanyVisits = {
        has_data: hasData(params.property),
        hidden_count: mockCompanies.hidden,
        property: params.property,
        range: range(),
        rows,
      };
      return HttpResponse.json(body);
    }),
    http.get<{ property: string; company: string }>(`${root}/companies/:company`, ({ params }) => {
      const denied = guard();
      if (denied) return denied;
      if (!known(params.property)) return problem(404, 'not_found', 'Not found');
      const wanted = decodeURIComponent(params.company);
      const seed = SEEDS.find(
        (s) => s.domain === wanted || crmRef(s.domain)?.key === wanted.toUpperCase(),
      );
      if (!seed) return problem(404, 'not_found', 'Not found');
      const people = PEOPLE[seed.domain] ?? [];
      const days = range();
      const detail: CompanyDetail = {
        people: mockCompanies.pii ? people.map((p, i) => personOf(p, i)) : [],
        people_hidden: !mockCompanies.pii,
        property: params.property,
        range: days,
        row: rowOf(seed),
        series: Array.from({ length: 7 }, (_, i) => ({
          day: dayIn(new Date(Date.now() - (6 - i) * 86_400_000)),
          pageviews: i === 6 ? 3 : (i * 2) % 5,
          people: i === 6 ? 2 : i % 3,
        })),
      };
      return HttpResponse.json(detail);
    }),
    http.get<{ property: string; person_id: string }>(
      `${root}/visitors/:person_id`,
      ({ params }) => {
        const denied = guard();
        if (denied) return denied;
        if (!known(params.property)) return problem(404, 'not_found', 'Not found');
        if (!mockCompanies.pii)
          return problem(403, 'forbidden', 'Personal analytics data is not available to you.', {
            reason: 'pii_required',
          });
        for (const [domain, list] of Object.entries(PEOPLE)) {
          const p = list.find((x) => x.id === params.person_id);
          if (!p) continue;
          const ref = crmRef(domain);
          const sessions = sessionsOf(p, ref);
          const touch = (s: VisitorSession) => ({
            at: s.started_at,
            campaign: s.utm_campaign,
            channel: s.channel,
            landing_path: s.entry_path,
            medium: s.utm_medium,
            source: s.utm_source,
          });
          const first = sessions[sessions.length - 1];
          const last = sessions[0];
          const view: VisitorView = {
            company: ref,
            person: {
              crm_person_key: p.email ? mockCrmPersonKey(p.email) : null,
              email: p.email,
              email_domain: domain,
              first_seen: seenAt(3),
              first_touch: first ? touch(first) : null,
              last_touch: last ? touch(last) : null,
              name: p.name,
              person_id: p.id,
            },
            property: params.property,
            range: range(),
            sessions,
          };
          return HttpResponse.json(view);
        }
        return problem(404, 'not_found', 'Not found');
      },
    ),
  ];
}
