import type { LocalRunnerReason } from '../api';

/** Why "This computer" cannot run threads, in plain words, by the API's stable codes. */
const COPY: ReadonlyMap<string, string> = new Map([
  ['more_than_one_person', 'More than one person uses this instance.'],
  ['not_local_instance', 'This instance is not running on the computer you are using.'],
  ['server_is_root', 'The server runs as root.'],
  ['server_in_container', 'The server runs in a container.'],
  ['tools_missing', 'Some programs threads need are not installed on this computer.'],
  ['toolchain_missing', 'The tools threads need on this computer are not installed yet.'],
  ['acknowledgement_required', 'An admin has not yet agreed that agents run as this account.'],
]);

/** The sentences for the reasons; a code without its own copy says what the server said. */
export function localRunnerReasons(reasons: readonly LocalRunnerReason[]): string[] {
  return reasons.map((r) => COPY.get(r.code) ?? (r.message || r.code.replaceAll('_', ' ')));
}
