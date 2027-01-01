import { ApiError } from '@wrapt/api-client/query';
import { writeErrorMessage } from '@/shell/states/write-error';
import type { InstallPlan, MarketplaceProblem } from './marketplaces-api';

/** What the screen shows for a refused or failed marketplace or install step. */
export interface MarketplaceErrorMessage {
  title: string;
  detail: string;
  /** The stable refusal code, shown small beside the copy as the mockup does; null for a failure. */
  code: string | null;
  /** The fingerprints a refusal carries (`marketplace_keys_changed`, `marketplace_keys_not_approved`). */
  fingerprints: string[];
  /** The plan a `permission_review_required` refusal carries, so the drawer can show it again. */
  plan: InstallPlan | null;
  /**
   * The change may have gone through: the answer was lost or the server failed. False for a
   * refusal, which changed nothing.
   */
  uncertain: boolean;
}

/** `[title, detail]` for every typed refusal of PL3b (plan section 5) and the install checks. */
const COPY: Record<string, readonly [string, string]> = {
  source_not_allowed: [
    'This source is not allowed.',
    'Only https, ssh and git@ URLs are accepted. Local paths need the instance setting that allows local sources.',
  ],
  index_missing: [
    'No marketplace index found.',
    'The repository has no wrapt-marketplace.json at that ref and folder. Check the ref and the subfolder.',
  ],
  index_invalid: [
    'The marketplace index is not valid.',
    'The index file does not follow the marketplace format. Ask its publisher to fix it. Nothing was stored.',
  ],
  index_older: [
    'This list is older than the one Wrapt already has.',
    'Nothing was changed. This can happen for a few minutes after a new list was published. If it stays, tell the people who run this marketplace.',
  ],
  index_number_reused: [
    'This marketplace published two different lists with the same number.',
    'Nothing was changed. Tell the people who run it.',
  ],
  index_signature_missing: [
    'The index lost its signature.',
    'This marketplace was signed before. Refresh is refused until the index is signed again. The stored copy is unchanged.',
  ],
  index_signature_invalid: [
    'The index signature does not verify.',
    'The index was not signed by an approved key, or it was changed after signing. Nothing was stored.',
  ],
  marketplace_keys_not_approved: [
    'The approved fingerprints do not match.',
    "The fingerprints you approved must equal the index's key set. Preview again and approve what is shown.",
  ],
  marketplace_keys_changed: [
    'The signing keys changed.',
    'The new index lists different keys and is signed by a stored key. Compare the new fingerprints, then approve them to apply the refresh.',
  ],
  marketplace_id_taken: [
    'That marketplace id is already added.',
    'A marketplace with this id exists from another URL. Remove it first or add the same URL.',
  ],
  marketplace_unavailable: [
    'The official marketplace cannot be used here.',
    'Open it in the list of marketplaces to see why. Nothing was changed.',
  ],
  marketplace_in_use: [
    'This marketplace cannot be removed yet.',
    'Plugins installed from it are still here. Remove them, and purge their data, first.',
  ],
  tag_missing: [
    'The release tag was not found.',
    'The index points at a tag that does not exist in the plugin repository. Nothing was installed.',
  ],
  tag_unsigned: [
    'The release tag is not signed.',
    'This marketplace is signed, so every tag must carry a valid signature from an approved key.',
  ],
  tag_signature_invalid: [
    'The release tag signature does not verify.',
    'The tag was not signed by an approved key, or it was changed after signing. Nothing was installed.',
  ],
  commit_mismatch: [
    'The tag points at a different commit.',
    'The index pins one commit, but the tag resolves to another. Nothing was installed.',
  ],
  hash_mismatch: [
    'The downloaded content does not match the pinned hash.',
    'The index pins a SHA-256 that the fetched archive does not have. Nothing was installed.',
  ],
  manifest_missing: [
    'The plugin has no manifest.',
    'The plugin folder holds no manifest at the pinned commit. Nothing was installed.',
  ],
  manifest_invalid: [
    'The plugin manifest is not valid.',
    'The manifest does not follow the plugin format. Ask the publisher to fix it. Nothing was installed.',
  ],
  manifest_mismatch: [
    'The manifest disagrees with the index.',
    'The id, version, kind, tier or compatibility in the manifest differs from what the index lists. Nothing was installed.',
  ],
  version_not_found: [
    'That version is not listed.',
    'The marketplace index has no such version of this plugin. Refresh the marketplace and choose a listed version.',
  ],
  version_yanked: [
    'This version was withdrawn.',
    'The publisher withdrew it. It is never chosen automatically and cannot be installed.',
  ],
  only_test_versions: [
    'There are only test versions so far.',
    'Choose one of them by its number, or wait for the first release.',
  ],
  version_needs_newer_wrapt: [
    'This version needs a newer Wrapt.',
    'Update Wrapt first, or choose another version.',
  ],
  version_incompatible: [
    'This version does not fit this Wrapt.',
    'It needs another version of Wrapt or of the plugin interface. Choose a version that fits.',
  ],
  version_republished: [
    'This version was published again with different content.',
    'A version that was seen before stays bound to its first content. Nothing was changed.',
  ],
  plugin_dependency_missing: [
    'A required plugin is missing or too old.',
    'Install or upgrade the plugins marked below first. Dependencies are not installed automatically.',
  ],
  plugin_dependency_incompatible: [
    'A required plugin is the wrong version.',
    'An installed plugin does not meet the version range this plugin needs. Upgrade it first.',
  ],
  plugin_dependency_cycle: [
    'The plugins need each other in a loop.',
    'This change would make plugins depend on each other in a circle. Nothing was changed.',
  ],
  plugin_dependent_incompatible: [
    'Another plugin needs the current version.',
    'An installed plugin requires a version range that this version does not meet. Upgrade or remove that plugin first.',
  ],
  directory_key_type_changed: [
    'This version changes the type of a contact field.',
    'An identifier or a field that the plugin already adds to contacts has another type in this version, so stored values would not fit. Ask its publisher to use a new name. Nothing was changed.',
  ],
  directory_key_removed: [
    'This version removes a contact field.',
    'An identifier or a field that the plugin already adds to contacts is missing in this version, while its values are still stored. Ask its publisher to keep it. Nothing was changed.',
  ],
  plugin_id_taken: [
    'A plugin with this id is already installed.',
    'Another plugin already uses this id. Remove it first, or upgrade it instead.',
  ],
  key_prefix_taken: [
    'A key prefix is already in use.',
    'The plugin claims an entity key prefix that another plugin owns. Nothing was installed.',
  ],
  service_tier_unsupported: [
    'Service plugins are not supported yet.',
    'Plugins that run as their own service arrive later. Only native and content plugins can be installed.',
  ],
  first_party_managed: [
    'This plugin is managed by the build.',
    'First-party plugins are linked into Wrapt. A new build changes them, not a marketplace.',
  ],
  permission_review_required: [
    'Review the permissions first.',
    'Approval is needed for this exact plan. If the plan changed since you looked, review it again, tick the box and install again.',
  ],
  fetch_failed: [
    'The repository could not be reached.',
    'Fetching failed. Check the address and the network, then try again. Nothing was stored.',
  ],
  tool_missing: [
    'This server needs git and ssh-keygen.',
    'Wrapt reads marketplaces with these two programs, and one of them is not installed where it runs. Install git and OpenSSH, then refresh.',
  ],
  archive_too_large: [
    'The download is too large.',
    'The plugin archive is over the size limit. Nothing was installed.',
  ],
};

/** Every refusal code with copy, in the order of the plan's table. */
export const REFUSAL_CODES: readonly string[] = Object.keys(COPY);

/** The two numbers behind a list that is too old, or the one that was used twice. */
function numbersLine(code: string, details: unknown): string {
  if (typeof details !== 'object' || details === null) return '';
  const { found, known, serial } = details as Record<string, unknown>;
  if (code === 'index_older' && typeof found === 'number' && typeof known === 'number')
    return `It has the number ${String(found)}, and Wrapt has number ${String(known)}. `;
  if (code === 'index_number_reused' && typeof serial === 'number')
    return `Both have the number ${String(serial)}. `;
  return '';
}

/** The copy of a code, or null when it is not a marketplace refusal. */
export function refusalCopy(
  code: string,
  details?: unknown,
): { title: string; detail: string } | null {
  const found = COPY[code];
  return found ? { title: found[0], detail: numbersLine(code, details) + found[1] } : null;
}

/** Why the last check of a marketplace did not work; the server's own sentence for a new code. */
export function checkProblemCopy(problem: MarketplaceProblem): { title: string; detail: string } {
  return (
    refusalCopy(problem.code, problem.details) ?? {
      title: 'The last check did not work.',
      detail: problem.message,
    }
  );
}

function extension(error: ApiError, key: string): unknown {
  return (error.problem as unknown as Record<string, unknown> | undefined)?.[key];
}

function fingerprintsOf(details: unknown): string[] {
  if (typeof details !== 'object' || details === null) return [];
  const list = (details as Record<string, unknown>)['fingerprints'];
  return Array.isArray(list) ? list.filter((v): v is string => typeof v === 'string') : [];
}

function planOf(details: unknown): InstallPlan | null {
  if (typeof details !== 'object' || details === null) return null;
  const plan = details as Record<string, unknown>;
  return typeof plan['plan_digest'] === 'string' && typeof plan['plugin_id'] === 'string'
    ? (details as InstallPlan)
    : null;
}

/**
 * The message for a failed marketplace or install step. Keyed by the problem's `module_code`,
 * else its `code`; `action` completes the generic sentence ("add the marketplace").
 */
export function marketplaceErrorMessage(error: unknown, action: string): MarketplaceErrorMessage {
  // A refusal (4xx) and the write guard's offline and maintenance answers changed nothing.
  const uncertain = !(
    error instanceof ApiError &&
    error.kind !== 'network' &&
    error.kind !== 'server' &&
    error.status < 500
  );
  if (error instanceof ApiError) {
    const moduleCode = extension(error, 'module_code');
    const code = typeof moduleCode === 'string' ? moduleCode : error.code;
    const details = extension(error, 'details');
    const copy = code === undefined ? null : refusalCopy(code, details);
    if (copy && code !== undefined) {
      // Only the server knows which Wrapt the version needs and which one this is.
      const needs = code === 'version_incompatible' ? error.problem?.detail : undefined;
      return {
        ...copy,
        ...(needs ? { detail: needs } : {}),
        code,
        fingerprints: fingerprintsOf(details),
        plan: code === 'permission_review_required' ? planOf(details) : null,
        // fetch_failed answers 503: the step changed nothing either way.
        uncertain: false,
      };
    }
  }
  return {
    title: `Couldn't ${action}`,
    detail: writeErrorMessage(error, action),
    code: null,
    fingerprints: [],
    plan: null,
    uncertain,
  };
}
