import { DEFAULT_PLUGINS } from './plan';

/**
 * The plugins the questions offer. A server lists its plugins only to a signed-in person, and the
 * questions come before that, so the list is here, and the apply switches these and no others. Threads and Loops are always on, and connectors turn on with their account.
 */
export interface PluginTile {
  id: string;
  name: string;
  description: string;
  /** Receives events or webhooks from the internet, so it needs a public address. */
  public?: boolean;
}

export interface PluginTileGroup {
  title: string;
  plugins: readonly PluginTile[];
}

/** Nothing in a build without plugins: `setupFlow` then leaves the question out. */
export const PLUGIN_GROUPS: readonly PluginTileGroup[] = __WRAPT_CORE__
  ? []
  : [
      {
        title: 'Work',
        plugins: [
          { id: 'tasks', name: 'Tasks', description: 'Tracker for all work' },
          { id: 'notes', name: 'Notes', description: 'Docs and knowledge base' },
          { id: 'boards', name: 'Boards', description: 'Whiteboards' },
          {
            id: 'meetings',
            name: 'Meetings',
            description: 'Recordings, transcripts, action items',
          },
        ],
      },
      {
        title: 'Customers and growth',
        plugins: [
          { id: 'crm', name: 'CRM', description: 'Companies, people, deals' },
          { id: 'campaigns', name: 'Campaigns', description: 'Campaigns and attribution' },
          { id: 'mail', name: 'Mail', description: 'Send from your own Gmail' },
          {
            id: 'revenue',
            name: 'Revenue',
            description: 'Stripe MRR, movements, cohorts',
            public: true,
          },
        ],
      },
      {
        title: 'Analytics',
        plugins: [
          {
            id: 'web-analytics',
            name: 'Web Analytics',
            description: 'Tracker, consent, conversions',
            public: true,
          },
          {
            id: 'product-analytics',
            name: 'Product Analytics',
            description: 'Events, funnels, metrics',
            public: true,
          },
          {
            id: 'ab-tests',
            name: 'A/B Tests',
            description: 'Flags, statistics, decisions',
            public: true,
          },
        ],
      },
    ];

export type PresetId = 'later' | 'basic' | 'full';

/** The presets; a choice of one's own is none of them. */
export const PRESETS: readonly {
  id: PresetId;
  title: string;
  line: string;
  plugins: readonly string[];
}[] = [
  { id: 'later', title: 'Will decide later', line: 'No plugins', plugins: [] },
  { id: 'basic', title: 'Basic', line: 'Tasks, Boards, Notes', plugins: DEFAULT_PLUGINS },
  {
    id: 'full',
    title: 'Full',
    line: 'All plugins',
    plugins: PLUGIN_GROUPS.flatMap((g) => g.plugins.map((p) => p.id)),
  },
];

/** The preset a choice equals, or `null`. */
export const presetOf = (chosen: readonly string[]): PresetId | null =>
  PRESETS.find(
    (p) => p.plugins.length === chosen.length && p.plugins.every((id) => chosen.includes(id)),
  )?.id ?? null;

/** `3 plugins`, or an empty text for none. */
export const pluginCountText = (chosen: readonly string[]): string =>
  chosen.length === 0
    ? ''
    : `${String(chosen.length)} ${chosen.length === 1 ? 'plugin' : 'plugins'}`;
