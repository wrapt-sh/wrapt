import { ApiError } from '@wrapt/api-client/query';
import { writeErrorMessage } from '@/shell/states/write-error';
import type { PluginAction, PluginRow } from './model';

/** What the screen shows for a refused or failed change. */
export interface PluginErrorMessage {
  title: string;
  detail: string;
  /** Every reason a purge is blocked, one line each; empty for anything else. */
  blockers: string[];
  /**
   * The change may have gone through: the answer was lost or the server failed. False for a
   * refusal, which changed nothing.
   */
  uncertain: boolean;
}

const VERBS: Record<PluginAction, string> = {
  enable: 'enable',
  disable: 'switch off',
  remove: 'remove',
  purge: 'purge',
};

function extension(error: ApiError, key: string): unknown {
  return (error.problem as unknown as Record<string, unknown> | undefined)?.[key];
}

function stringList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : [];
}

interface Blocker {
  code: string;
  count?: number;
  store?: string;
}

function blockerList(value: unknown): Blocker[] {
  if (!Array.isArray(value)) return [];
  const out: Blocker[] = [];
  for (const item of value as unknown[]) {
    if (typeof item !== 'object' || item === null) continue;
    const { code, count, store } = item as Record<string, unknown>;
    if (typeof code !== 'string') continue;
    out.push({
      code,
      ...(typeof count === 'number' ? { count } : {}),
      ...(typeof store === 'string' ? { store } : {}),
    });
  }
  return out;
}

/** The answer to a change that was asked from a list the admin saw, when the list has moved. */
export interface ChangedList {
  code: 'plugin_dependents_changed' | 'plugin_requirements_changed';
  /** The current list: plugins that need the foundation, or plugins the target needs. */
  ids: string[];
}

/** The new list from a 409 `plugin_dependents_changed` or `plugin_requirements_changed`; else null. */
export function changedList(error: unknown): ChangedList | null {
  if (!(error instanceof ApiError)) return null;
  const moduleCode = extension(error, 'module_code');
  const code = typeof moduleCode === 'string' ? moduleCode : error.code;
  if (code === 'plugin_dependents_changed') {
    return { code, ids: stringList(extension(error, 'dependents')) };
  }
  if (code === 'plugin_requirements_changed') {
    return { code, ids: stringList(extension(error, 'requires')) };
  }
  return null;
}

/** "A", "A and B", "A, B and C". */
function joinNames(names: readonly string[]): string {
  if (names.length <= 1) return names.join('');
  return `${names.slice(0, -1).join(', ')} and ${names[names.length - 1] ?? ''}`;
}

/** The codes that are reasons a purge cannot run; a refusal's `blockers[]` may carry any of them. */
const PURGE_BLOCKERS: ReadonlySet<string> = new Set([
  'privacy_request_open',
  'plugin_legal_hold',
  'plugin_external_deletion_pending',
  'plugin_purge_unsupported',
  'plugin_purge_safeguards_unavailable',
]);

function blockerLine(blocker: Blocker, name: string): string {
  const n = blocker.count;
  switch (blocker.code) {
    case 'privacy_request_open':
      return `A privacy request that may touch ${name}'s data is open${
        n === undefined ? '' : ` (${String(n)})`
      }. Finish it first.`;
    case 'plugin_legal_hold':
      return `A legal hold applies to ${name}'s data${
        n === undefined ? '' : ` (${String(n)})`
      }. Purge stays blocked until it is released.`;
    case 'plugin_external_deletion_pending':
      return `Cleanup in ${blocker.store ?? 'an external store'} is still pending${
        n === undefined ? '' : ` (${String(n)} objects)`
      }. Try again when it finishes.`;
    case 'plugin_purge_unsupported':
      return `${name} has no purge handler yet, so its data can't be proven deleted. Purge is not available for it yet.`;
    case 'plugin_purge_safeguards_unavailable':
      return 'The privacy checks could not run, so nothing was purged. Try again.';
    default:
      return blocker.code;
  }
}

/**
 * The message for a failed plugin change (the PL3a error table). Keyed by the problem's
 * `module_code`, else its `code`; plugin ids in the extensions are shown as the names in `names`
 * (the id when a name is missing).
 */
export function pluginErrorMessage(
  error: unknown,
  action: PluginAction,
  plugin: Pick<PluginRow, 'id' | 'name'>,
  names: ReadonlyMap<string, string>,
): PluginErrorMessage {
  const name = plugin.name === '' ? plugin.id : plugin.name;
  const verb = VERBS[action];
  const title = `Couldn't ${verb} ${name}`;
  // A refusal (4xx) and the write guard's offline and maintenance answers changed nothing; a
  // transport or server failure, or anything unknown, may have committed before the answer was lost.
  const uncertain = !(
    error instanceof ApiError &&
    error.kind !== 'network' &&
    error.kind !== 'server' &&
    error.status < 500
  );
  const say = (detail: string, blockers: string[] = []): PluginErrorMessage => ({
    title,
    detail,
    blockers,
    uncertain,
  });
  const label = (id: string) => names.get(id) ?? id;

  if (error instanceof ApiError) {
    const moduleCode = extension(error, 'module_code');
    const code = typeof moduleCode === 'string' ? moduleCode : error.code;

    switch (code) {
      case 'plugin_required_by': {
        const by = stringList(extension(error, 'required_by')).map(label);
        const who = by.length === 0 ? 'other plugins' : joinNames(by);
        return say(
          `Can't ${verb} ${name}: ${who} ${by.length === 1 ? 'requires' : 'require'} it. Switch those off first.`,
        );
      }
      case 'plugin_requires_disabled': {
        const needs = stringList(extension(error, 'requires')).map(label);
        const who = needs.length === 0 ? 'other plugins' : joinNames(needs);
        return say(
          `Can't enable ${name}: it needs ${who}, which ${needs.length === 1 ? 'is' : 'are'} not enabled.`,
        );
      }
      case 'plugin_dependents_changed': {
        const now = stringList(extension(error, 'dependents')).map(label);
        const head = `The plugins that need ${name} changed while you were looking`;
        return say(
          `${head}${now.length === 0 ? '' : `: ${joinNames(now)}`}. Check the new list and confirm again.`,
        );
      }
      case 'plugin_requirements_changed': {
        const now = stringList(extension(error, 'requires')).map(label);
        const head = `What ${name} needs changed while you were looking.`;
        return say(
          `${head}${now.length === 0 ? '' : ` It now needs ${joinNames(now)} switched on first.`} Check the new list and confirm again.`,
        );
      }
      case 'plugin_dependents_not_purged': {
        const by = stringList(extension(error, 'dependents')).map(label);
        if (by.length === 0)
          return say(`Can't purge ${name}: plugins that need it are not purged yet.`);
        const one = by.length === 1;
        return say(
          `Can't purge ${name}: ${joinNames(by)} ${one ? 'needs' : 'need'} it and ${one ? 'is' : 'are'} not purged yet. Purge ${one ? 'it' : 'them'} first.`,
        );
      }
      case 'plugin_cascade_unsupported':
        return say(
          `${name} isn't a foundation plugin, so the plugins that need it can't be switched off with it.`,
        );
      case 'plugin_core':
        return say(`${name} is a core plugin and never changes state.`);
      case 'plugin_not_removable':
        return say(`${name} can't be removed yet. Disable it instead.`);
      case 'plugin_invalid_state':
        return say(`${name} changed while you were looking. Reload and try again.`);
      case 'plugin_not_in_maintenance':
        return say('Purge starts from maintenance. Remove the plugin first.');
      case 'plugin_unavailable':
      case 'not_found':
        return say(`${name} is not installed any more.`);
      default:
        break;
    }

    if (code !== undefined && PURGE_BLOCKERS.has(code)) {
      const listed = blockerList(extension(error, 'blockers'));
      const all = listed.length > 0 ? listed : [{ code }];
      const lines = all.map((b) => blockerLine(b, name));
      return say(
        lines.length === 1
          ? (lines[0] ?? '')
          : `${name} cannot be purged yet: ${String(lines.length)} things block it.`,
        lines,
      );
    }
    if (error.kind === 'not_found') return say(`${name} is not installed any more.`);
    if (error.kind === 'forbidden') return say('You need admin rights to change plugins.');
  }
  return say(writeErrorMessage(error, `${verb} ${name}`));
}
