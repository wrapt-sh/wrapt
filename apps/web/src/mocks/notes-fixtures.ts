/**
 * Fictional Notes data for the mock API and the mock collaboration socket (WK2b D15). Every name
 * and address is invented; the people are the mock sign-in users (Maya Lind, Tom Becker and others).
 */

// The unions of the server's `SpaceKind` and `SpaceRole`; mocks may not import a module's types.
export type SpaceKind = 'workspace' | 'restricted' | 'private';
export type SpaceRole = 'viewer' | 'commenter' | 'editor' | 'admin';
export type ShareRole = Exclude<SpaceRole, 'admin'>;
export type SpaceSlug =
  'product' | 'engineering' | 'growth' | 'customers' | 'leadership' | 'partners' | 'private';
export type PersonSlug = 'maya' | 'tom' | 'ines' | 'omar';

export interface FixtureSpace {
  slug: SpaceSlug;
  name: string;
  icon: string | null;
  kind: SpaceKind;
  /** What every member of the organisation holds in a workspace space. */
  defaultRole: SpaceRole;
  /** Explicit members (by mock person). A private space belongs to each user separately. */
  members: Partial<Record<PersonSlug, SpaceRole>>;
}

export const FIXTURE_SPACES: readonly FixtureSpace[] = [
  {
    slug: 'product',
    name: 'Product',
    icon: null,
    kind: 'workspace',
    defaultRole: 'editor',
    members: { maya: 'admin' },
  },
  {
    slug: 'engineering',
    name: 'Engineering',
    icon: null,
    kind: 'workspace',
    defaultRole: 'editor',
    members: { maya: 'admin' },
  },
  {
    slug: 'growth',
    name: 'Growth',
    icon: null,
    kind: 'workspace',
    defaultRole: 'editor',
    members: {},
  },
  // Everyone reads and nobody writes here: the viewer cases of the screens.
  {
    slug: 'customers',
    name: 'Customers',
    icon: null,
    kind: 'workspace',
    defaultRole: 'viewer',
    members: {},
  },
  {
    slug: 'leadership',
    name: 'Leadership',
    icon: null,
    kind: 'restricted',
    defaultRole: 'editor',
    members: { maya: 'admin' },
  },
  {
    slug: 'private',
    name: 'Private',
    icon: null,
    kind: 'private',
    defaultRole: 'editor',
    members: {},
  },
];

export interface FixtureNote {
  number: number;
  title: string;
  icon?: string;
  space: SpaceSlug;
  /** The number of the parent page (same space). */
  parent?: number;
  owner: PersonSlug;
  /** Minutes before the fixture "now" the page was last updated. */
  updatedMinutesAgo: number;
  attached?: string[];
  markdown: string;
  /** The people the page is shared with, by its owner (NTS-FR-91). */
  sharedWith?: readonly { person: PersonSlug; role: ShareRole; daysAgo: number }[];
}

export const PRICING_MARKDOWN = `The new pricing page replaces the grid with three plans. This page holds the copy and the open questions; the task [[T-1]] tracks the rollout.

> [!NOTE]
> Prices are placeholders until finance signs off. Nothing here is public.

## Plans

- **Starter**: for a single team, billed monthly.
- **Team**: adds review queues and audit history.
- **Company**: single sign-on and a named contact.

## Open questions

- [ ] Do we show annual prices first? @maya to decide
- [x] Keep the free trial at 14 days
- [ ] Add a comparison table for agent usage

## Plan comparison

| Plan | Seats | Support |
| --- | --- | --- |
| Starter | 5 | Email |
| Team | 50 | Email and chat |
| Company | Unlimited | Named contact |

## Next steps

1. Review the copy with Tom.
2. Hand the final text to design.
3. Ship behind the flag on Friday.
`;

/** N-14 mirrors the mockup's default Notes page (UI5 D13); its backlinks are in `links.ts`. */
export const THREAD_VMS_MARKDOWN = `Every thread runs in its own VM built from the base image. The image carries our skills, the wrapt CLI, language toolchains, and read access to company data through the wrapt MCP server.

## What a new thread gets

- A VM from \`base-2026.10.18\` (8 vCPU, 32 GB), ready in about 5 seconds from the warm pool
- Repos cloned at the branch you pick, with the linked task attached
- A shared Claude or Codex account from the pool, picked by remaining weekly quota
- Read access to meetings, notes, CRM, A/B tests, web and product analytics. Write access to tasks and notes only.

## Account rotation

When an account hits a rate limit, the thread pauses, saves the agent session, and resumes on the account with the most headroom. [[T-212]] implements this.

> [!NOTE]
> Accounts belong to the pool. Threads borrow them; people never own them.

## Open work

- [x] Warm pool of three VMs during working hours
- [ ] Base image 2026.10 with new toolchains [[T-209]]
- [ ] Rotate automatically on rate limit [[T-212]]
`;

const note = (
  number: number,
  title: string,
  space: SpaceSlug,
  fields: Partial<Omit<FixtureNote, 'number' | 'title' | 'space'>> = {},
): FixtureNote => ({
  number,
  title,
  space,
  owner: 'maya',
  updatedMinutesAgo: 60 * number,
  markdown: `A short fictional page about ${title.toLowerCase()}.\n`,
  ...fields,
});

/** About a dozen pages, nested; N-4 is the rich one (every block type) and is attached to T-1. */
export const FIXTURE_NOTES: readonly FixtureNote[] = [
  note(1, 'Product handbook', 'product', {
    icon: '📘',
    updatedMinutesAgo: 300,
    markdown: `How the product team works at Wrapt Example.

## Rituals

- Monday planning
- Friday demo

## Where things live

- Plans and bets: [[N-2]]
- Release steps: [[N-5]]
`,
  }),
  note(2, 'Roadmap', 'product', {
    parent: 1,
    icon: '🗺️',
    updatedMinutesAgo: 240,
    markdown: `Three bets for the quarter.

## Bets

1. Faster onboarding
2. A pricing page that explains itself
3. Review queues for agent work
`,
  }),
  note(3, 'Q4 plan', 'product', {
    parent: 2,
    updatedMinutesAgo: 200,
    markdown: `## Goals

- [x] Ship the review queue
- [ ] Publish the new pricing page
- [ ] Interview ten customers

## Risks

> [!WARNING]
> The pricing work depends on finance approval.
`,
  }),
  note(4, 'Pricing page copy', 'product', {
    parent: 2,
    icon: '💰',
    updatedMinutesAgo: 20,
    attached: ['T-1'],
    markdown: PRICING_MARKDOWN,
  }),
  note(5, 'Release process', 'product', {
    parent: 1,
    updatedMinutesAgo: 180,
    owner: 'tom',
    markdown: `## Steps

1. Freeze the branch.
2. Run the checks.
3. Announce in the team channel.

Contact: releases@wrapt.example
`,
  }),
  note(6, 'Weekly sync notes', 'product', { updatedMinutesAgo: 90 }),
  note(7, 'Beta feedback summary', 'growth', {
    icon: '💬',
    updatedMinutesAgo: 50,
    markdown: `## What people liked

- Search is fast
- The peek drawer

## What to fix

- [ ] Empty states
- [ ] Keyboard shortcuts for the tree
`,
  }),
  note(8, 'Architecture overview', 'engineering', { icon: '🏗️', updatedMinutesAgo: 400 }),
  note(9, 'Runbook: deploys', 'engineering', { parent: 8, owner: 'tom', updatedMinutesAgo: 380 }),
  note(10, 'Launch checklist', 'growth', { parent: 7, updatedMinutesAgo: 70 }),
  note(11, 'Customer interview template', 'customers', { updatedMinutesAgo: 500 }),
  note(12, 'Hiring plan 2027', 'leadership', { icon: '🧑‍💼', updatedMinutesAgo: 600 }),
  note(13, 'My scratchpad', 'private', {
    updatedMinutesAgo: 10,
    markdown: `- Ideas for the offsite
- Questions for Tom
`,
  }),
];

/**
 * The pages that mirror the mockup (UI5 D13): N-14 is its default page, N-15 an empty one. They
 * are not part of `FIXTURE_NOTES` (tree and key numbering tests count those); `dev:mock` and the
 * page tests add them with `seedMirrorNotes()`.
 */
export const MIRROR_NOTES: readonly FixtureNote[] = [
  note(14, 'Wrapt: thread VMs and shared accounts', 'engineering', {
    updatedMinutesAgo: 60 * 24 * 2,
    attached: ['T-209', 'T-212'],
    markdown: THREAD_VMS_MARKDOWN,
  }),
  // An empty page: "Untitled" and no blocks (the starter chips show).
  note(15, 'Untitled', 'product', { updatedMinutesAgo: 5, markdown: '' }),
];

/** A restricted teamspace that Maya is not in. */
export const SHARED_SPACE: FixtureSpace = {
  slug: 'partners',
  name: 'Partners',
  icon: null,
  kind: 'restricted',
  defaultRole: 'editor',
  members: { tom: 'admin', omar: 'editor' },
};

/**
 * Pages shared with people (NTS-FR-91; the mockup's Shared section), added by `seedSharedNotes()`:
 * Maya's own "Interviews", "Runner cost estimates" from Tom's private space, and one page of the
 * Partners teamspace, under a page she cannot open.
 */
export const SHARED_NOTES: readonly FixtureNote[] = [
  note(16, 'Interviews', 'private', {
    updatedMinutesAgo: 60 * 24 * 6,
    markdown: `What ten customers told us about their first week.

## What to ask next

- Who set up the first project?
- What did they try before?
`,
    sharedWith: [
      { person: 'ines', role: 'editor', daysAgo: 8 },
      { person: 'tom', role: 'viewer', daysAgo: 6 },
    ],
  }),
  note(17, 'Interview guide', 'private', { parent: 16, updatedMinutesAgo: 60 * 24 * 7 }),
  note(18, 'Runner cost estimates', 'private', {
    owner: 'tom',
    updatedMinutesAgo: 60 * 24 * 5,
    markdown: `What a warm pool costs us each month, before we decide.

- Two idle runners per project
- Night and weekend scale-down
`,
    sharedWith: [
      { person: 'maya', role: 'commenter', daysAgo: 5 },
      { person: 'ines', role: 'viewer', daysAgo: 5 },
    ],
  }),
  note(19, 'Prices per provider', 'private', {
    owner: 'tom',
    parent: 18,
    updatedMinutesAgo: 60 * 24 * 6,
  }),
  note(20, 'Partner program', 'partners', {
    owner: 'omar',
    updatedMinutesAgo: 60 * 24 * 14,
    sharedWith: [{ person: 'ines', role: 'editor', daysAgo: 13 }],
  }),
  note(21, 'Demo script for pilots', 'partners', {
    owner: 'omar',
    parent: 20,
    updatedMinutesAgo: 60 * 24 * 12,
    markdown: `The order I show things in, and what to skip.
`,
    sharedWith: [{ person: 'maya', role: 'viewer', daysAgo: 12 }],
  }),
];

/** The one applied agent edit on N-4 (the "Agent edits" tab and its revert). */
export const FIXTURE_AGENT_EDIT = {
  noteNumber: 4,
  id: '0198f0c0-4000-7000-8000-000000000001',
  sourceRef: 'TH-1',
  minutesAgo: 25,
  summary: { changed: 1, inserted: 2, deleted: 0 },
} as const;

/** The edit of N-4 that applied through proposal PC-13 (its record names the proposal). */
export const FIXTURE_PROPOSAL_EDIT = {
  noteNumber: 4,
  id: '0198f0c0-4000-7000-8000-000000000002',
  sourceRef: 'TH-2',
  proposal: 'PC-13',
  minutesAgo: 90,
  summary: { changed: 1, inserted: 0, deleted: 0 },
} as const;
