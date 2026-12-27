/**
 * Fictional meetings for the mock server (CC2b G8.3): the four meetings of the development seed
 * (`crates/modules/meetings/impl/src/seed.rs`: Growth sync, the Northwind call, a private 1:1 and
 * a meeting its owner skipped) with the mockup's content, plus enough more to fill Today, This
 * week and Earlier, one meeting whose insights failed, one still processing and two upcoming
 * calendar meetings for the Recorder. People and companies are invented, at `.example` domains.
 * Dates are relative to the clock, so the groups stay right whenever the mock runs.
 */
import type {
  ActionItem,
  Capture,
  Chapter,
  Decision,
  InsightsState,
  MeetingCategory,
  MeetingKind,
  MeetingPlatform,
  Participant,
  PersonSummary,
  RecordDecision,
  DecisionReason,
  Segment,
  Speaker,
  Topic,
} from './meetings-types';

export const MAYA_ID = '0192f3a0-0000-7000-8000-000000000001';
export const TOM_ID = '0192f3a0-0000-7000-8000-000000000002';

export interface Person {
  name: string;
  email: string;
  internal: boolean;
  userId?: string;
}

const MAYA: Person = {
  name: 'Maya Lind',
  email: 'maya@wrapt.example',
  internal: true,
  userId: MAYA_ID,
};
const TOM: Person = {
  name: 'Tom Becker',
  email: 'tom@wrapt.example',
  internal: true,
  userId: TOM_ID,
};
const SOFIA: Person = { name: 'Sofia Reyes', email: 'sofia@wrapt.example', internal: true };
const PRIYA: Person = { name: 'Priya Nair', email: 'priya@wrapt.example', internal: true };
const ELENA: Person = { name: 'Elena Varga', email: 'elena@northwind.example', internal: false };
const MARCUS: Person = { name: 'Marcus Dale', email: 'marcus@northwind.example', internal: false };
const HANA: Person = { name: 'Hana Kimura', email: 'hana@larkspur.example', internal: false };
const JONAS: Person = { name: 'Jonas Weber', email: 'jonas@kestrel.example', internal: false };
const PAT: Person = { name: 'Pat Okafor', email: 'pat@vendor.example', internal: false };

/** A transcript line: seconds into the call, who says it and the words. */
export interface Line {
  at: number;
  who: string;
  text: string;
}

export interface ItemFx {
  text: string;
  owner?: Person;
  side: 'internal' | 'external';
  due?: string;
  phrase?: string;
  at: number;
  state: ActionItem['state'];
  /** The task `T-n` of an accepted item. */
  task?: string;
  edited?: string[];
}

export interface MeetingFx {
  no: number;
  title: string;
  /** Days before today (negative: ahead). */
  daysAgo: number;
  /** Clock hours and minutes of the start, in the viewer's zone. */
  at: [number, number];
  minutes: number;
  platform: MeetingPlatform;
  kind: MeetingKind;
  category: MeetingCategory;
  decision: RecordDecision;
  reason?: DecisionReason;
  insights: InsightsState;
  status: 'scheduled' | 'imported';
  owner: Person;
  people: Person[];
  /** Speakers that are anonymous labels in the note (their names are not known). */
  anonymous?: string[];
  summary?: string;
  lines: Line[];
  /** A second note of the same call, with fewer lines (the alternative capture). */
  secondNote?: { by: Person; lines: Line[] };
  chapters: [number, string, string?][];
  decisions: { text: string; at: number; dismissed?: string }[];
  items: ItemFx[];
  topics: [string, 'theme' | 'free'][];
  discussed?: { ref: string; title: string }[];
}

export const FIXTURES: MeetingFx[] = [
  {
    no: 48,
    title: 'Weekly planning',
    daysAgo: 0,
    at: [8, 30],
    minutes: 28,
    platform: 'meet',
    kind: 'internal',
    category: 'team',
    decision: 'import',
    insights: 'done',
    status: 'imported',
    owner: MAYA,
    people: [MAYA, TOM, SOFIA],
    summary:
      'The team agreed the order of work for the week: the Northwind dashboard first, then the webinar emails. Tom takes the dashboard draft.',
    lines: [
      { at: 6, who: MAYA.name, text: 'Let us fix the order of work for this week.' },
      { at: 40, who: TOM.name, text: 'The Northwind dashboard draft is the most urgent.' },
      { at: 95, who: SOFIA.name, text: 'The webinar emails can wait until Wednesday.' },
    ],
    chapters: [[0, 'Order of work']],
    decisions: [{ text: 'Northwind dashboard first, webinar emails after', at: 95 }],
    items: [
      {
        text: 'Draft the Northwind dashboard',
        owner: TOM,
        side: 'internal',
        due: '2026-10-30',
        phrase: 'by Thursday',
        at: 40,
        state: 'suggested',
        task: 'T-24',
      },
    ],
    topics: [['planning', 'free']],
  },
  {
    no: 47,
    title: 'Support triage',
    daysAgo: 0,
    at: [7, 45],
    minutes: 20,
    platform: 'zoom',
    kind: 'internal',
    category: 'team',
    decision: 'import',
    insights: 'running',
    status: 'imported',
    owner: TOM,
    people: [TOM, PRIYA],
    summary: 'Tom and Priya went through the open support requests of the week.',
    lines: [
      { at: 10, who: TOM.name, text: 'Four requests are open, two are about billing.' },
      { at: 55, who: PRIYA.name, text: 'I will take the billing ones.' },
    ],
    chapters: [],
    decisions: [],
    items: [],
    topics: [],
  },
  {
    no: 46,
    title: 'Larkspur Bank: security review',
    daysAgo: 2,
    at: [15, 0],
    minutes: 60,
    platform: 'zoom',
    kind: 'external',
    category: 'unknown',
    decision: 'import',
    insights: 'failed',
    status: 'imported',
    owner: MAYA,
    people: [MAYA, TOM, HANA],
    anonymous: ['Speaker 2'],
    summary:
      'Larkspur asked how session recordings are stored and who can read them. They want the security answers in writing before the pilot.',
    lines: [
      { at: 14, who: MAYA.name, text: 'Welcome. We will start with how recordings are stored.' },
      { at: 48, who: HANA.name, text: 'Who inside your company can read a transcript?' },
      {
        at: 80,
        who: 'Speaker 2',
        text: 'Only the people who were in the call, and admins who are granted access.',
      },
      { at: 190, who: HANA.name, text: 'We need that in writing before the pilot starts.' },
    ],
    chapters: [
      [0, 'Storage and access'],
      [190, 'Next steps'],
    ],
    decisions: [],
    items: [],
    topics: [],
  },
  {
    no: 42,
    title: 'Maya and Tom: 1:1',
    daysAgo: 3,
    at: [14, 0],
    minutes: 25,
    platform: 'meet',
    kind: 'internal',
    category: 'one_on_one',
    decision: 'import_private',
    reason: 'one_on_one',
    insights: 'waiting_eu_route',
    status: 'imported',
    owner: MAYA,
    people: [MAYA, TOM],
    summary: 'A private 1:1 about workload and priorities for the next two weeks.',
    lines: [
      { at: 8, who: MAYA.name, text: 'How is your workload looking for the next two weeks?' },
      {
        at: 20,
        who: TOM.name,
        text: 'Manageable. I would like to focus on the onboarding test first.',
      },
      { at: 300, who: MAYA.name, text: 'Good. Let us keep the webinar as the second priority.' },
    ],
    chapters: [],
    decisions: [],
    items: [],
    topics: [],
  },
  {
    no: 39,
    title: 'Vendor negotiation prep',
    daysAgo: 4,
    at: [9, 0],
    minutes: 30,
    platform: 'meet',
    kind: 'external',
    category: 'unknown',
    decision: 'skip',
    reason: 'manual_skip',
    insights: 'none',
    status: 'imported',
    owner: MAYA,
    people: [MAYA, PRIYA, PAT],
    lines: [],
    chapters: [],
    decisions: [],
    items: [],
    topics: [],
  },
  {
    no: 41,
    title: 'Growth sync',
    daysAgo: 7,
    at: [10, 0],
    minutes: 42,
    platform: 'meet',
    kind: 'internal',
    category: 'team',
    decision: 'import',
    insights: 'done',
    status: 'imported',
    owner: MAYA,
    people: [MAYA, SOFIA, PRIYA, TOM],
    summary:
      '## Growth sync\n\nThe annual-billing default leads on checkout starts but reached two thirds of its planned sample. The team agreed to extend the test to 21 days, to hold a webinar on Nov 5 and to start the trial-length test after the onboarding test concludes.\n\n### Next steps\n\nSofia updates the test plan to 21 days, and Tom reviews the launch brief before the webinar.',
    lines: [
      {
        at: 12,
        who: MAYA.name,
        text: 'Morning. Three things today: the pricing test, the webinar, and what we test next. Sofia, start with the pricing test?',
      },
      {
        at: 31,
        who: SOFIA.name,
        text: 'Annual as the default is ahead. Checkout starts are 4.6% on B against 4.1% on control, so roughly plus thirteen percent. But we are only at two thirds of the planned sample.',
      },
      {
        at: 65,
        who: TOM.name,
        text: 'Is anyone unhappy about being pushed to annual? That is what I would worry about with pilot customers.',
      },
      {
        at: 100,
        who: MAYA.name,
        text: 'Then we do not call it early. Let us extend it to twenty-one days.',
      },
      {
        at: 122,
        who: SOFIA.name,
        text: 'Fine by me. I will extend it and move the end date to the twenty-seventh.',
      },
      {
        at: 288,
        who: PRIYA.name,
        text: 'The webinar page draft is in staging. I kept the hero short, then the agenda and the speakers.',
      },
      {
        at: 362,
        who: TOM.name,
        text: 'Could we get Northwind on it? Their reviewers stopped re-explaining the billing rules once the notes were in place.',
      },
      { at: 390, who: MAYA.name, text: 'Yes. Tom, ask them for a quote or a short case study.' },
      {
        at: 735,
        who: SOFIA.name,
        text: 'Next experiment. I think trial length matters more than the page now. Fourteen days is not enough to get through onboarding.',
      },
      {
        at: 821,
        who: MAYA.name,
        text: 'Agreed. Write it up as a proposal with the hypothesis and guardrails. It starts after the onboarding test concludes.',
      },
      {
        at: 2285,
        who: MAYA.name,
        text: 'Recap: extend the pricing test, webinar page and emails by Friday, Tom asks Northwind for a quote, Sofia writes the trial-length proposal.',
      },
    ],
    secondNote: {
      by: TOM,
      lines: [
        {
          at: 31,
          who: SOFIA.name,
          text: 'Annual as the default is ahead, about plus thirteen percent, at two thirds of the sample.',
        },
        { at: 100, who: MAYA.name, text: 'We do not call it early. Extend to twenty-one days.' },
      ],
    },
    chapters: [
      [0, 'Pricing test'],
      [288, 'Webinar'],
      [735, 'Next test: trial length'],
      [2285, 'Recap'],
    ],
    decisions: [
      { text: 'Extend the pricing test to 21 days; no early call', at: 100 },
      { text: 'Webinar on Nov 5, 17:00 CET', at: 288 },
      { text: 'Trial-length test waits until the onboarding test concludes', at: 821 },
      { text: 'Skip the second webinar date', at: 300, dismissed: 'Not decided' },
    ],
    items: [
      {
        text: 'Extend the pricing test to 21 days and update the end date',
        owner: SOFIA,
        side: 'internal',
        at: 122,
        state: 'accepted',
        task: 'T-21',
      },
      {
        text: 'Write the trial-length test proposal with hypothesis and guardrails',
        owner: SOFIA,
        side: 'internal',
        due: '2026-10-27',
        phrase: 'next week',
        at: 821,
        state: 'accepted',
        task: 'T-22',
      },
      {
        text: 'Ask Northwind for a quote or short case study for the webinar',
        owner: TOM,
        side: 'internal',
        due: '2026-10-23',
        phrase: 'by Friday',
        at: 390,
        state: 'suggested',
        task: 'T-8',
      },
      {
        text: 'Finish the webinar landing page and the three-email sequence',
        owner: PRIYA,
        side: 'internal',
        due: '2026-10-23',
        phrase: 'by Friday',
        at: 2285,
        state: 'suggested',
        edited: ['text'],
        task: 'T-9',
      },
      {
        text: 'Share the pricing test readout with the board',
        side: 'internal',
        at: 2285,
        state: 'dismissed',
      },
      {
        text: 'Book the webinar speakers',
        side: 'external',
        at: 288,
        state: 'external',
      },
    ],
    topics: [
      ['pricing', 'theme'],
      ['webinar', 'free'],
      ['trial length', 'free'],
    ],
    discussed: [{ ref: 'T-4', title: 'Review the launch brief' }],
  },
  {
    no: 40,
    title: 'Northwind: pilot week 3 check-in',
    daysAgo: 11,
    at: [16, 0],
    minutes: 38,
    platform: 'zoom',
    kind: 'external',
    category: 'unknown',
    decision: 'import',
    insights: 'done',
    status: 'imported',
    owner: TOM,
    people: [MAYA, TOM, ELENA, MARCUS],
    summary:
      'Week three of the pilot: reviewers at Northwind spend less time on billing rules. They asked for a shared dashboard and agreed to a short case study.',
    lines: [
      { at: 10, who: MAYA.name, text: 'Thanks for joining. How is week three going on your side?' },
      {
        at: 25,
        who: ELENA.name,
        text: 'Good. Our reviewers stopped re-explaining the billing rules once the notes were in place.',
      },
      {
        at: 95,
        who: MARCUS.name,
        text: 'We would like a shared dashboard so the whole team sees the coverage numbers.',
      },
      { at: 140, who: TOM.name, text: 'We can set that up. I will send a draft by Tuesday.' },
      {
        at: 1300,
        who: ELENA.name,
        text: 'A short case study is fine for us, if we can review the text first.',
      },
      { at: 1330, who: MAYA.name, text: 'Of course. Tom will send you a draft.' },
    ],
    chapters: [
      [0, 'Pilot status'],
      [95, 'Shared dashboard'],
      [1300, 'Case study'],
    ],
    decisions: [{ text: 'Northwind reviews the case study text before it is published', at: 1300 }],
    items: [
      {
        text: 'Send Northwind a draft of the shared dashboard',
        owner: TOM,
        side: 'internal',
        due: '2026-10-20',
        phrase: 'by Tuesday',
        at: 140,
        state: 'accepted',
        task: 'T-23',
      },
      {
        text: 'Review the case study text with Northwind',
        side: 'external',
        at: 1300,
        state: 'suggested',
      },
    ],
    topics: [
      ['pilot', 'free'],
      ['case study', 'free'],
    ],
  },
  {
    no: 38,
    title: 'Company all-hands',
    daysAgo: 16,
    at: [16, 0],
    minutes: 45,
    platform: 'meet',
    kind: 'internal',
    category: 'company_wide',
    decision: 'import',
    insights: 'done',
    status: 'imported',
    owner: MAYA,
    people: [MAYA, TOM, SOFIA, PRIYA],
    summary: 'Quarter in review: the pilot started, the webinar is planned, hiring continues.',
    lines: [
      { at: 20, who: MAYA.name, text: 'Welcome to the quarterly all-hands.' },
      { at: 600, who: SOFIA.name, text: 'The pricing test is the biggest open question.' },
    ],
    chapters: [
      [0, 'Welcome'],
      [600, 'Growth'],
    ],
    decisions: [],
    items: [],
    topics: [['company', 'theme']],
  },
  // Upcoming calendar meetings (the Recorder's Next meetings).
  {
    no: 43,
    title: 'Kestrel Robotics: intro call',
    daysAgo: -1,
    at: [11, 0],
    minutes: 30,
    platform: 'meet',
    kind: 'external',
    category: 'unknown',
    decision: 'import',
    insights: 'none',
    status: 'scheduled',
    owner: TOM,
    people: [TOM, JONAS],
    lines: [],
    chapters: [],
    decisions: [],
    items: [],
    topics: [],
  },
  {
    no: 44,
    title: 'All-hands',
    daysAgo: -3,
    at: [16, 0],
    minutes: 45,
    platform: 'meet',
    kind: 'internal',
    category: 'company_wide',
    decision: 'import',
    insights: 'none',
    status: 'scheduled',
    owner: MAYA,
    people: [MAYA, TOM, SOFIA, PRIYA],
    lines: [],
    chapters: [],
    decisions: [],
    items: [],
    topics: [],
  },
];

// ---------------------------------------------------------------------------------------------
// Builders: the fixtures as the API's DTOs
// ---------------------------------------------------------------------------------------------

const uuid = (kind: number, no: number, n = 0): string =>
  `0198f1c0-${String(kind).padStart(4, '0')}-7000-8000-${String(no * 100 + n).padStart(12, '0')}`;

export const meetingId = (no: number): string => uuid(6000, no);
export const captureId = (no: number, n = 0): string => uuid(6100, no, n);
export const speakerId = (no: number, n: number, capture = 0): string =>
  uuid(6200 + capture, no, n);
export const itemId = (no: number, n: number): string => uuid(6300, no, n);
export const decisionId = (no: number, n: number): string => uuid(6400, no, n);
const chapterId = (no: number, n: number): string => uuid(6500, no, n);
const participantId = (no: number, n: number): string => uuid(6600, no, n);

const iso = (ms: number): string => new Date(ms).toISOString();

/** The start of the fixture as epoch ms, for `now`. */
export function startOf(fx: MeetingFx, now: number): number {
  const base = new Date(now);
  // The calendar day is the viewer's: the screens group and label days in the local zone.
  const y = base.getFullYear();
  const m = base.getMonth();
  const d = base.getDate() - fx.daysAgo;
  const day = new Date(y, m, d).getTime();
  const start = new Date(y, m, d, fx.at[0], fx.at[1]).getTime();
  // Today's calls are over: never later than a minute before the clock.
  return fx.daysAgo === 0
    ? Math.max(day, Math.min(start, now - 120_000 - fx.minutes * 60_000))
    : start;
}

export const personSummary = (p: Person): PersonSummary => ({
  name: p.name,
  external: !p.internal,
  user_id: p.userId ?? null,
  avatar_url: null,
});

export function participantsOf(fx: MeetingFx): Participant[] {
  return fx.people.map((p, i) => ({
    id: participantId(fx.no, i),
    name: p.name,
    email: p.email,
    internal: p.internal,
    user_id: p.userId ?? null,
    avatar_url: null,
    role: p.name === fx.owner.name ? 'organiser' : 'attendee',
    response: 'accepted',
    attended: fx.status === 'imported',
  }));
}

export interface TranscriptRecord {
  captureId: string;
  version: number;
  speakers: Speaker[];
  segments: Segment[];
}

function transcriptOf(fx: MeetingFx, lines: Line[], capture: string, n: number): TranscriptRecord {
  const labels = [...new Set(lines.map((l) => l.who))];
  const speakers: Speaker[] = labels.map((label, i) => {
    const person = fx.people.find((p) => p.name === label);
    const anonymous = fx.anonymous?.includes(label) === true;
    const index = fx.people.findIndex((p) => p.name === label);
    return {
      id: speakerId(fx.no, i, n),
      label,
      display_name: label,
      participant_id: person && index >= 0 ? participantId(fx.no, index) : null,
      renamable: anonymous,
      rule: label === MAYA.name && n === 0 ? 'granola_me' : person ? 'granola_name' : 'label',
    };
  });
  const segments: Segment[] = lines.map((line, i) => {
    const next = lines[i + 1]?.at ?? line.at + 20;
    const speaker = speakers.find((s) => s.label === line.who);
    const named = fx.people.some((p) => p.name === line.who);
    return {
      seq: i + 1,
      start_ms: line.at * 1000,
      end_ms: Math.max(line.at + 3, Math.min(next, line.at + 60)) * 1000,
      speaker: line.who,
      speaker_id: speaker?.id ?? null,
      text: line.text,
      rule: line.who === MAYA.name && n === 0 ? 'granola_me' : named ? 'granola_name' : 'label',
    };
  });
  return { captureId: capture, version: 1, speakers, segments };
}

export interface CaptureRecord {
  view: Capture;
  transcript: TranscriptRecord;
}

export function capturesOf(fx: MeetingFx, now: number): CaptureRecord[] {
  if (fx.status === 'scheduled' || fx.lines.length === 0) return [];
  const start = startOf(fx, now);
  const first: CaptureRecord = {
    view: {
      id: captureId(fx.no),
      note_id: `not_mock_${String(fx.no)}`,
      primary: true,
      status: 'imported',
      failure_reason: null,
      created_at: iso(start + fx.minutes * 60_000 + 120_000),
      owner: personSummary(fx.owner),
    },
    transcript: transcriptOf(fx, fx.lines, captureId(fx.no), 0),
  };
  const records = [first];
  if (fx.secondNote) {
    records.push({
      view: {
        id: captureId(fx.no, 1),
        note_id: `not_mock_${String(fx.no)}_b`,
        primary: false,
        status: 'imported',
        failure_reason: null,
        created_at: iso(start + fx.minutes * 60_000 + 300_000),
        owner: personSummary(fx.secondNote.by),
      },
      transcript: transcriptOf(fx, fx.secondNote.lines, captureId(fx.no, 1), 1),
    });
  }
  return records;
}

export function chaptersOf(fx: MeetingFx): Chapter[] {
  return fx.chapters.map(([at, title, summary], i) => ({
    id: chapterId(fx.no, i),
    title,
    start_ms: at * 1000,
    summary: summary ?? null,
  }));
}

export function decisionsOf(fx: MeetingFx): Decision[] {
  const rows = fx.decisions.map((d, i) => ({ d, i }));
  const active = rows.filter(({ d }) => d.dismissed === undefined);
  const dismissed = rows.filter(({ d }) => d.dismissed !== undefined);
  return [...active, ...dismissed].map(({ d, i }) => ({
    id: decisionId(fx.no, i),
    text: d.text,
    state: d.dismissed === undefined ? ('active' as const) : ('dismissed' as const),
    dismiss_reason: d.dismissed ?? null,
    edited: false,
    evidence: [{ start_ms: d.at * 1000, end_ms: d.at * 1000 + 20_000 }],
  }));
}

/**
 * The tasks of the items that the small Tasks seed does not hold: `T-n`, the item's text
 * as the title, where the task stands and its type. The suggested ones are T-8 and T-9 of that
 * seed, retitled to match.
 */
export const LINKED_TASKS: readonly [
  number,
  string,
  'todo' | 'in_progress' | 'in_review',
  string,
][] = [
  [21, 'Extend the pricing test to 21 days and update the end date', 'in_progress', 'ab'],
  [22, 'Write the trial-length test proposal with hypothesis and guardrails', 'in_review', 'ab'],
  [23, 'Send Northwind a draft of the shared dashboard', 'in_progress', 'sales'],
];

/** A suggestion nobody has accepted or turned down: the API lists these first. */
export const notYetTask = (item: ActionItem): boolean => item.state === 'suggested';

export function itemsOf(fx: MeetingFx): ActionItem[] {
  const rows = fx.items.map((it, i): ActionItem => ({
    id: itemId(fx.no, i),
    text: it.text,
    owner: it.owner ? personSummary(it.owner) : null,
    owner_side: it.side,
    due_date: it.due ?? null,
    due_phrase: it.phrase ?? null,
    state: it.state,
    task_ref: it.task ?? null,
    edited_fields: it.edited ?? [],
    evidence: [{ start_ms: it.at * 1000, end_ms: it.at * 1000 + 20_000 }],
    evidence_ms: it.at * 1000,
  }));
  // The ones that are not tasks yet first (the API's order).
  return [...rows.filter(notYetTask), ...rows.filter((r) => !notYetTask(r))];
}

export function topicsOf(fx: MeetingFx): Topic[] {
  return fx.topics.map(([name, kind]) => ({
    name,
    kind,
    slug: name.toLowerCase().replace(/[^a-z0-9]+/g, '-'),
  }));
}
