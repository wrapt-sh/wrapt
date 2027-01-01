import type {
  InstallPlan,
  MarketplaceLeftOut,
  MarketplacePlugin,
  MarketplaceVersion,
  MarketplaceView,
} from './marketplaces-api';

/** The chip beside a marketplace: Official, Signed, Unsigned or Local (a local source wins). */
export type TrustKind = 'official' | 'signed' | 'unsigned' | 'local';

export function trustKind(m: Pick<MarketplaceView, 'trust' | 'local'>): TrustKind {
  if (m.local) return 'local';
  if (m.trust === 'first-party') return 'official';
  return m.trust === 'verified' ? 'signed' : 'unsigned';
}

/** `[label, tooltip]` of each chip. */
export const TRUST_COPY: Record<TrustKind, readonly [string, string]> = {
  official: [
    'Official',
    'Published by Wrapt. Its list and releases are checked with keys that are part of Wrapt.',
  ],
  signed: ['Signed', 'Added with approved signing keys; the index and tags are signature-checked.'],
  unsigned: ['Unsigned', 'Versions are pinned by commit and hash only.'],
  local: ['Local', 'A folder or file URL on this machine.'],
};

/** What the Marketplace column shows under the name: the URL, with `@ ref` when it has one. */
export function sourceLine(m: Pick<MarketplaceView, 'url' | 'ref_name'>): string {
  const ref = m.ref_name ?? '';
  return ref === '' ? m.url : `${m.url} @ ${ref}`;
}

/** Why the official marketplace cannot be used, as `[title, what it means for the reader]`. */
export const UNAVAILABLE_COPY: Record<
  NonNullable<MarketplaceView['unavailable']>,
  readonly [string, string]
> = {
  no_keys: [
    'Plugins from Wrapt come with a later version.',
    'You do not have to do anything. When you update Wrapt to that version, they are offered here. Marketplaces of your own work already: choose Add marketplace.',
  ],
  id_taken: [
    'The official marketplace cannot be used on this server.',
    'Plugins were installed here from another marketplace with the same id. Remove them, purge their data and start Wrapt again.',
  ],
};

/** What the page offers for a plugin of a marketplace. */
export type PluginOffer =
  | { kind: 'install' }
  | { kind: 'update'; version: string }
  | { kind: 'current' }
  /** Only versions with a suffix such as `-rc.1` are left: somebody has to choose one by name. */
  | { kind: 'choose' }
  /** It is there already, from somewhere else. */
  | { kind: 'taken'; by: string }
  | { kind: 'none' };

export const isTestVersion = (version: string): boolean => version.includes('-');

const installable = (v: Pick<MarketplaceVersion, 'yanked' | 'compatible'>): boolean =>
  !v.yanked && v.compatible;

export function offerOf(p: MarketplacePlugin): PluginOffer {
  if (p.taken_by) return { kind: 'taken', by: p.taken_by };
  if (p.update) return { kind: 'update', version: p.update };
  const has = p.installed_version ?? null;
  if (has === null && p.latest_version) return { kind: 'install' };
  if (has !== null && has === p.latest_version) return { kind: 'current' };
  // The list has the newest version first.
  const at = p.versions.findIndex((v) => v.version === has);
  const newer = at < 0 ? p.versions : p.versions.slice(0, at);
  if (newer.some((v) => installable(v) && isTestVersion(v.version))) return { kind: 'choose' };
  const newest = p.versions.find(installable)?.version;
  return has !== null && newest === has ? { kind: 'current' } : { kind: 'none' };
}

/** The version the install drawer opens with. Nobody gets a test version without choosing it. */
export const firstChoice = (p: MarketplacePlugin): string | null =>
  (hasInstalled(p) ? p.update : p.latest_version) ?? null;

/** The publisher took the installed version back. */
export const isWithdrawn = (p: MarketplacePlugin): boolean =>
  p.versions.some((v) => v.version === p.installed_version && v.yanked);

/** The versions of one plugin that need a newer Wrapt, and the plugins that do as a whole. */
export function leftOut(list: readonly MarketplaceLeftOut[]): {
  versions: (plugin: string) => string[];
  plugins: string[];
} {
  return {
    versions: (plugin) =>
      list.flatMap((l) => (l.plugin === plugin && l.version ? [l.version] : [])),
    plugins: list.flatMap((l) => (l.version ? [] : [l.plugin])),
  };
}

/** `1.1.0 (withdrawn)`, `1.3.0 (incompatible)`, `1.2.0 (latest)`, as the mockup's version select. */
export function versionOptionLabel(
  v: Pick<MarketplaceVersion, 'version' | 'yanked' | 'compatible'>,
  latest: string | null,
): string {
  const flag = v.yanked ? ' (withdrawn)' : !v.compatible ? ' (incompatible)' : '';
  return `${v.version}${flag}${v.version === latest ? ' (latest)' : ''}`;
}

/** The tag text of a version in the plugin list: withdrawn and incompatible ones say so. */
export function versionTagLabel(
  v: Pick<MarketplaceVersion, 'version' | 'yanked' | 'compatible'>,
): string {
  return `${v.version}${v.yanked ? ' · withdrawn' : !v.compatible ? ' · incompatible' : ''}`;
}

export const hasInstalled = (p: Pick<MarketplacePlugin, 'installed_version'>): boolean =>
  p.installed_version !== null && p.installed_version !== undefined;

/** The permission lists the review always shows, in the mockup's order. */
export const PERMISSION_LISTS: readonly (readonly [string, string])[] = [
  ['scopes', 'Scopes'],
  ['data_classes', 'Data classes'],
  ['toolsets', 'Toolsets'],
  ['egress', 'Network access'],
  ['secrets', 'Secrets'],
  ['events_publish', 'Events it publishes'],
  ['events_consume', 'Events it consumes'],
  ['mcp_tools', 'MCP tools'],
  ['jobs', 'Jobs'],
  ['settings', 'Settings'],
];
/** Lists the manifest may add; shown only when they hold something. */
const EXTRA_LISTS: Record<string, string> = {
  search_providers: 'Search providers',
  review_handlers: 'Review handlers',
  uses_settings: 'Settings of others it reads',
  uses_contracts: 'Other plugins it asks',
};

export interface PermissionRow {
  text: string;
  /** `added` rows are the widened ones; `removed` rows were in the installed version only. */
  kind: 'same' | 'added' | 'removed';
}
export interface PermissionSection {
  key: string;
  label: string;
  rows: PermissionRow[];
}

/** The manifest's `permissions` block as lists of strings; anything else is dropped. */
export function permissionLists(permissions: unknown): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  if (typeof permissions !== 'object' || permissions === null) return out;
  for (const [key, value] of Object.entries(permissions as Record<string, unknown>)) {
    if (Array.isArray(value)) {
      out[key] = value.filter((v): v is string => typeof v === 'string');
    }
  }
  return out;
}

/**
 * The review, list by list. On an upgrade each list shows the new entries (the added ones marked
 * widened) and then the removed ones; a list the diff does not mention is unchanged.
 */
export function permissionSections(plan: InstallPlan): PermissionSection[] {
  const lists = permissionLists(plan.permissions);
  const diff = plan.permission_diff?.lists;
  const keys = [
    ...PERMISSION_LISTS.map(([key]) => key),
    ...Object.keys(lists).filter((key) => !PERMISSION_LISTS.some(([k]) => k === key)),
  ];
  const label = (key: string) =>
    PERMISSION_LISTS.find(([k]) => k === key)?.[1] ?? EXTRA_LISTS[key] ?? key.replaceAll('_', ' ');
  const sections = keys.map((key): PermissionSection => {
    const now = lists[key] ?? [];
    const change = diff?.[key];
    const rows: PermissionRow[] = now.map((text) => ({
      text,
      kind: change?.added.includes(text) === true ? 'added' : 'same',
    }));
    for (const text of change?.removed ?? []) rows.push({ text, kind: 'removed' });
    return { key, label: label(key), rows };
  });
  return sections.filter(
    (s) => PERMISSION_LISTS.some(([key]) => key === s.key) || s.rows.length > 0,
  );
}

/**
 * What a plugin that is a program of its own can do with its scopes that the list does not say: it
 * may ask in the name of a person who did not ask for anything.
 */
export function readsInBackground(plan: InstallPlan): string | null {
  const scopes = permissionLists(plan.permissions).scopes ?? [];
  return plan.tier === 'process' && scopes.length > 0
    ? 'While it works in the background, this plugin may read, in the modules listed here, also records that are shared with only one person.'
    : null;
}

/** The signature line of the drawer. */
export function signatureLine(plan: InstallPlan): { ok: boolean; text: string } {
  const { marketplace_signed: signed, tag, tag_signature_verified: verified } = plan.signature;
  if (!signed) return { ok: false, text: 'Unsigned: pinned by commit and hash only' };
  if (tag === null || tag === undefined)
    return { ok: true, text: 'Marketplace signed; this version is pinned without a tag' };
  return {
    ok: verified,
    text: `Marketplace signed, tag ${tag} ${verified ? 'verified' : 'not verified'}`,
  };
}

/** `Satisfied (0.1.0)`, `Missing` or `Too old or switched off (0.2.0)`. */
export function dependencyLine(d: InstallPlan['dependencies'][number]): string {
  if (d.satisfied) return `Satisfied (${d.installed ?? ''})`;
  return d.installed === null || d.installed === undefined
    ? 'Missing'
    : `Too old or switched off (${d.installed})`;
}

export const TIER_LABEL: Record<string, string> = {
  native: 'Native tier',
  process: 'Program',
  service: 'Service tier',
  content: 'Content tier',
};

/** The tier beside the kind: `module · program`. The same word as the tag of the review. */
export const tierName = (tier: string): string => (tier === 'process' ? 'program' : tier);
