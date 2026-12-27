import { MOCK_USERS } from './fixtures';

/*
 * Fictional boards and templates for the Boards mock (BD3). The shapes follow the REST DTOs of
 * `crates/modules/boards/api` (hand-typed in `modules/boards/types.ts`; a mock may not import a
 * module's types, so the little it needs is declared here). Fictional data only.
 */

export type FixtureRole = 'viewer' | 'commenter' | 'editor' | 'owner';

export interface FixtureBoard {
  number: number;
  title: string;
  description: string;
  /** Index into `MOCK_USERS`. */
  owner: number;
  visibility: 'org' | 'restricted';
  orgRole: FixtureRole;
  itemCount: number;
  source: { kind: string; ref?: string } | null;
  /** Users (indexes into `MOCK_USERS`) who starred it. */
  starredBy: number[];
  /** User index and role of each member besides the owner. */
  members: [number, FixtureRole][];
  /** When the signed-in users last opened it (index into `MOCK_USERS`, ISO time). */
  opened: [number, string][];
  updatedAt: string;
  createdAt: string;
  isTemplate?: boolean;
  templateCategory?: string;
  archivedAt?: string;
  deletedAt?: string;
}

export const userId = (index: number): string => {
  const entry = MOCK_USERS[index];
  if (!entry) throw new Error(`fixture user ${String(index)} missing`);
  return entry.user.id;
};

export interface FixtureFolder {
  number: number;
  name: string;
  createdAt: string;
}

/** The workspace folders of the mockup (`BD_FOLDERS`): Planning, Retros and Research. */
export const FIXTURE_FOLDERS: readonly FixtureFolder[] = [
  { number: 1, name: 'Planning', createdAt: '2026-10-01T09:00:00Z' },
  { number: 2, name: 'Retros', createdAt: '2026-10-01T09:05:00Z' },
  { number: 3, name: 'Research', createdAt: '2026-10-01T09:10:00Z' },
];

/** Which folder each fixture board is in (mockup `BOARD_LIST`), by board number. */
export const FIXTURE_FOLDER_OF: Readonly<Record<number, number>> = {
  3: 1,
  7: 2,
  11: 1,
  12: 3,
  14: 3,
};

export const FIXTURE_BOARDS: readonly FixtureBoard[] = [
  {
    number: 3,
    title: 'Q4 planning',
    description: 'Initiatives and owners for the quarter.',
    owner: 0,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 74,
    source: { kind: 'template', ref: 'kanban' },
    starredBy: [],
    members: [],
    opened: [[0, '2026-10-23T16:00:00Z']],
    updatedAt: '2026-10-12T10:00:00Z',
    createdAt: '2026-10-01T09:00:00Z',
  },
  {
    number: 5,
    title: 'Old roadmap',
    description: 'Archived after the Q3 review.',
    owner: 0,
    visibility: 'org',
    orgRole: 'viewer',
    itemCount: 18,
    source: null,
    starredBy: [],
    members: [],
    opened: [],
    updatedAt: '2026-09-02T10:00:00Z',
    createdAt: '2026-08-01T09:00:00Z',
    archivedAt: '2026-09-30T09:00:00Z',
  },
  {
    number: 4,
    title: 'Scratch pad',
    description: '',
    owner: 0,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 3,
    source: null,
    starredBy: [],
    members: [],
    opened: [],
    updatedAt: '2026-10-10T10:00:00Z',
    createdAt: '2026-10-10T09:00:00Z',
    deletedAt: '2026-10-20T09:00:00Z',
  },
  {
    number: 7,
    title: 'Sprint 41 retro',
    description: 'What to start, stop and continue.',
    owner: 0,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 27,
    source: { kind: 'template', ref: 'retro' },
    starredBy: [0],
    members: [],
    opened: [[0, '2026-10-24T09:00:00Z']],
    updatedAt: '2026-10-20T15:00:00Z',
    createdAt: '2026-10-19T09:00:00Z',
  },
  {
    number: 9,
    title: 'Checkout flow',
    description: 'Screens and decisions of the new checkout.',
    owner: 1,
    visibility: 'restricted',
    orgRole: 'viewer',
    itemCount: 24,
    source: { kind: 'template', ref: 'flow' },
    starredBy: [],
    members: [[0, 'editor']],
    opened: [],
    updatedAt: '2026-10-16T11:00:00Z',
    createdAt: '2026-10-14T09:00:00Z',
  },
  {
    number: 11,
    title: 'Story map: Agents API',
    description: 'Activities and stories for the Agents API release.',
    owner: 4,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 96,
    source: { kind: 'template', ref: 'storymap' },
    starredBy: [0],
    members: [],
    opened: [[0, '2026-10-22T10:00:00Z']],
    updatedAt: '2026-10-18T14:00:00Z',
    createdAt: '2026-10-05T09:00:00Z',
  },
  {
    number: 12,
    title: 'Pricing experiments brainstorm',
    description: 'Ideas for the next pricing tests.',
    owner: 5,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 38,
    source: { kind: 'template', ref: 'brainstorm' },
    starredBy: [0],
    members: [],
    opened: [],
    updatedAt: '2026-10-19T13:00:00Z',
    createdAt: '2026-10-17T09:00:00Z',
  },
  {
    number: 14,
    title: 'Onboarding journey',
    description: 'The new-user journey, moved over from Miro.',
    owner: 3,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 61,
    source: { kind: 'miro', ref: 'board-example-1' },
    starredBy: [],
    members: [],
    opened: [],
    updatedAt: '2026-10-20T12:00:00Z',
    createdAt: '2026-10-18T09:00:00Z',
  },
  {
    number: 16,
    title: 'Leadership offsite',
    description: 'Only the people listed here can see it.',
    owner: 5,
    visibility: 'restricted',
    orgRole: 'viewer',
    itemCount: 12,
    source: null,
    starredBy: [],
    members: [],
    opened: [],
    updatedAt: '2026-10-21T09:00:00Z',
    createdAt: '2026-10-21T08:00:00Z',
  },
  {
    number: 20,
    title: 'Customer discovery',
    description: 'Our interview synthesis layout.',
    owner: 5,
    visibility: 'org',
    orgRole: 'editor',
    itemCount: 41,
    source: null,
    starredBy: [],
    members: [],
    opened: [],
    updatedAt: '2026-09-15T09:00:00Z',
    createdAt: '2026-09-15T09:00:00Z',
    isTemplate: true,
    templateCategory: 'Company',
  },
];

/** The highest board number of the fixtures; new boards continue after it. */
export const FIXTURE_LAST_NUMBER = Math.max(...FIXTURE_BOARDS.map((b) => b.number));

export interface FixtureShape {
  t: string;
  x: number;
  y: number;
  w: number;
  h: number;
  color: string | null;
}
export interface FixturePreview {
  x: number;
  y: number;
  width: number;
  height: number;
  shapes: FixtureShape[];
}
export interface FixtureTemplate {
  id: string;
  title: string;
  description: string;
  category: string;
  preview: FixturePreview | null;
}

const sticky = (x: number, y: number, color: string): FixtureShape => ({
  t: 'sticky',
  x,
  y,
  w: 140,
  h: 140,
  color,
});
const frame = (x: number, y: number, w: number, h: number): FixtureShape => ({
  t: 'frame',
  x,
  y,
  w,
  h,
  color: null,
});
const shape = (t: string, x: number, y: number, w: number, h: number): FixtureShape => ({
  t,
  x,
  y,
  w,
  h,
  color: null,
});

const box = (
  t: string,
  x: number,
  y: number,
  w: number,
  h: number,
  color: string | null,
): FixtureShape => ({ t, x, y, w, h, color });

/** The preview of a template as the server draws it: the bounds, and the shapes, frames first. */
function previewOf(shapes: FixtureShape[]): FixturePreview {
  const left = Math.min(...shapes.map((s) => s.x));
  const top = Math.min(...shapes.map((s) => s.y));
  const right = Math.max(...shapes.map((s) => s.x + s.w));
  const bottom = Math.max(...shapes.map((s) => s.y + s.h));
  const frames = shapes.filter((s) => s.t === 'frame');
  const ordered = [...frames, ...shapes.filter((s) => s.t !== 'frame')];
  return { x: left, y: top, width: right - left, height: bottom - top, shapes: ordered };
}

const columns = (count: number, width: number, gap: number): number[] =>
  Array.from({ length: count }, (_, i) => i * (width + gap));

const RETRO = previewOf([
  ...columns(3, 320, 40).map((x) => frame(x, 0, 320, 520)),
  sticky(20, 60, 'light_green'),
  sticky(20, 230, 'light_green'),
  sticky(380, 60, 'light_pink'),
  sticky(380, 230, 'light_pink'),
  sticky(740, 60, 'light_yellow'),
  sticky(740, 230, 'light_yellow'),
]);
const KANBAN = previewOf([
  ...columns(4, 280, 30).map((x) => frame(x, 0, 280, 560)),
  ...columns(4, 280, 30).flatMap((x) => [
    shape('card', x + 20, 60, 240, 90),
    shape('card', x + 20, 170, 240, 90),
  ]),
]);
const STORYMAP = previewOf([
  frame(0, 200, 1000, 260),
  frame(0, 480, 1000, 260),
  ...columns(5, 180, 20).map((x) => shape('card', x, 0, 180, 80)),
  ...columns(5, 180, 20).flatMap((x) => [
    sticky(x + 20, 230, 'light_yellow'),
    sticky(x + 20, 510, 'light_blue'),
  ]),
]);
const FLOW = previewOf([
  shape('shape', 120, 0, 120, 60),
  shape('shape', 100, 120, 160, 70),
  shape('shape', 110, 250, 140, 100),
  shape('shape', 0, 420, 160, 70),
  shape('shape', 220, 420, 160, 70),
  shape('shape', 120, 550, 120, 60),
]);
const BRAINSTORM = previewOf([
  shape('shape', 250, 220, 200, 100),
  sticky(40, 20, 'yellow'),
  sticky(280, 0, 'light_pink'),
  sticky(520, 20, 'light_green'),
  sticky(560, 200, 'light_blue'),
  sticky(520, 400, 'orange'),
  sticky(280, 420, 'violet'),
  sticky(40, 400, 'cyan'),
  sticky(0, 200, 'light_yellow'),
]);

/* The four templates of the Boards v1 workspace step: every item box, frames first, as the server draws them. */
const SWOT = previewOf([
  box('frame', 0, 0, 560, 520, 'grey'),
  box('frame', 600, 0, 560, 520, 'grey'),
  box('frame', 0, 560, 560, 520, 'grey'),
  box('frame', 600, 560, 560, 520, 'grey'),
  box('text', 0, -140, 900, 80, null),
  box('sticky', 30, 80, 160, 140, 'green'),
  box('sticky', 230, 80, 160, 140, 'green'),
  box('sticky', 30, 260, 160, 140, 'green'),
  box('sticky', 230, 260, 160, 140, 'green'),
  box('sticky', 630, 80, 160, 140, 'red'),
  box('sticky', 830, 80, 160, 140, 'red'),
  box('sticky', 630, 260, 160, 140, 'red'),
  box('sticky', 830, 260, 160, 140, 'red'),
  box('sticky', 30, 640, 160, 140, 'blue'),
  box('sticky', 230, 640, 160, 140, 'blue'),
  box('sticky', 30, 820, 160, 140, 'blue'),
  box('sticky', 230, 820, 160, 140, 'blue'),
  box('sticky', 630, 640, 160, 140, 'yellow'),
  box('sticky', 830, 640, 160, 140, 'yellow'),
  box('sticky', 630, 820, 160, 140, 'yellow'),
  box('sticky', 830, 820, 160, 140, 'yellow'),
]);
const JOURNEY = previewOf([
  box('frame', 0, 0, 340, 760, 'grey'),
  box('frame', 380, 0, 340, 760, 'grey'),
  box('frame', 760, 0, 340, 760, 'grey'),
  box('frame', 1140, 0, 340, 760, 'grey'),
  box('frame', 1520, 0, 340, 760, 'grey'),
  box('text', 0, -140, 1200, 80, null),
  box('sticky', 30, 100, 280, 180, 'blue'),
  box('sticky', 30, 320, 280, 180, 'yellow'),
  box('sticky', 30, 540, 280, 180, 'red'),
  box('sticky', 410, 100, 280, 180, 'blue'),
  box('sticky', 410, 320, 280, 180, 'yellow'),
  box('sticky', 410, 540, 280, 180, 'red'),
  box('sticky', 790, 100, 280, 180, 'blue'),
  box('sticky', 790, 320, 280, 180, 'yellow'),
  box('sticky', 790, 540, 280, 180, 'red'),
  box('sticky', 1170, 100, 280, 180, 'blue'),
  box('sticky', 1170, 320, 280, 180, 'yellow'),
  box('sticky', 1170, 540, 280, 180, 'red'),
  box('sticky', 1550, 100, 280, 180, 'blue'),
  box('sticky', 1550, 320, 280, 180, 'yellow'),
  box('sticky', 1550, 540, 280, 180, 'red'),
]);
const PRIORITISATION = previewOf([
  box('frame', 0, 0, 520, 420, 'grey'),
  box('frame', 560, 0, 520, 420, 'grey'),
  box('frame', 0, 460, 520, 420, 'grey'),
  box('frame', 560, 460, 520, 420, 'grey'),
  box('text', 0, -140, 900, 80, null),
  box('text', -320, 0, 280, 80, null),
  box('text', -320, 460, 280, 80, null),
  box('text', 0, 900, 520, 80, null),
  box('text', 560, 900, 520, 80, null),
  box('sticky', 30, 80, 150, 140, 'green'),
  box('sticky', 190, 80, 150, 140, 'green'),
  box('sticky', 350, 80, 150, 140, 'green'),
  box('sticky', 590, 80, 150, 140, 'blue'),
  box('sticky', 750, 80, 150, 140, 'blue'),
  box('sticky', 910, 80, 150, 140, 'blue'),
  box('sticky', 30, 540, 150, 140, 'yellow'),
  box('sticky', 190, 540, 150, 140, 'yellow'),
  box('sticky', 590, 540, 150, 140, 'red'),
  box('sticky', 750, 540, 150, 140, 'red'),
]);
const SPRINT = previewOf([
  box('frame', 0, 0, 440, 820, 'grey'),
  box('frame', 480, 0, 440, 820, 'grey'),
  box('frame', 960, 0, 440, 820, 'grey'),
  box('frame', 1440, 0, 440, 820, 'grey'),
  box('text', 0, -140, 1400, 80, null),
  box('card', 30, 80, 380, 180, null),
  box('card', 30, 290, 380, 180, null),
  box('card', 30, 500, 380, 180, null),
  box('card', 510, 80, 380, 180, null),
  box('card', 510, 290, 380, 180, null),
  box('card', 510, 500, 380, 180, null),
  box('card', 990, 80, 380, 180, null),
  box('card', 990, 290, 380, 180, null),
  box('card', 1470, 80, 380, 180, null),
  box('card', 1470, 290, 380, 180, null),
]);

/** The built-in templates, Blank first, as `GET /api/v1/board-templates` lists them. */
export const BUILTIN_TEMPLATES: readonly FixtureTemplate[] = [
  {
    id: 'blank',
    title: 'Blank board',
    description: 'An empty canvas.',
    category: 'All',
    preview: null,
  },
  {
    id: 'retro',
    title: 'Retrospective',
    description: 'Start, Stop, Continue columns with room for stickies.',
    category: 'Retrospectives',
    preview: RETRO,
  },
  {
    id: 'kanban',
    title: 'Kanban',
    description: 'Backlog, Doing, Review and Done frames with cards.',
    category: 'Planning',
    preview: KANBAN,
  },
  {
    id: 'storymap',
    title: 'User story map',
    description: 'Activities across the top, stories in releases below.',
    category: 'Planning',
    preview: STORYMAP,
  },
  {
    id: 'flow',
    title: 'Flowchart',
    description: 'Start, process and decision shapes joined by connectors.',
    category: 'Flows',
    preview: FLOW,
  },
  {
    id: 'brainstorm',
    title: 'Brainstorm',
    description: 'A topic in the middle and idea stickies around it.',
    category: 'Brainstorm',
    preview: BRAINSTORM,
  },
  {
    id: 'swot',
    title: 'SWOT analysis',
    description: 'Strengths, Weaknesses, Opportunities and Threats in four frames.',
    category: 'Planning',
    preview: SWOT,
  },
  {
    id: 'journey',
    title: 'Customer journey map',
    description: 'Five stages with touchpoints, feelings and pain points joined by connectors.',
    category: 'Flows',
    preview: JOURNEY,
  },
  {
    id: 'prioritisation',
    title: '2x2 prioritisation',
    description: 'Impact against effort: quick wins, big bets, fill-ins and time sinks.',
    category: 'Planning',
    preview: PRIORITISATION,
  },
  {
    id: 'sprint',
    title: 'Sprint planning',
    description: 'A sprint goal and Backlog, Sprint, Doing and Done frames with cards.',
    category: 'Planning',
    preview: SPRINT,
  },
];
