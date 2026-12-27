import type { DiscoveredMachine } from '@wrapt/api-client/platform';

/** The port a machine's pairing listens on unless it says otherwise (OV4b, D8). */
export const DEFAULT_PAIRING_PORT = 8097;

/**
 * An OpenSSH SHA-256 fingerprint in groups of four after `SHA256:` (mockup `rnpGroups`), so two
 * people can read it out and compare it: `SHA256:q3Vt 9KxL m2Pa …`. Anything that is not a
 * `SHA256:` fingerprint is returned as it is.
 */
export function fingerprintGroups(fingerprint: string): string {
  const at = fingerprint.indexOf(':');
  if (at < 0) return fingerprint;
  const digest = fingerprint.slice(at + 1);
  return `${fingerprint.slice(0, at + 1)}${(digest.match(/.{1,4}/g) ?? []).join(' ')}`;
}

/** What a found machine puts in the Address field: `host`, with `:port` unless it is the default one. */
export function machineAddress(machine: Pick<DiscoveredMachine, 'address' | 'port'>): string {
  return machine.port === DEFAULT_PAIRING_PORT
    ? machine.address
    : `${machine.address}:${String(machine.port)}`;
}

/** Whole minutes from `now` to `iso`, at least 1: "expires in 60 minutes". */
export function minutesUntil(iso: string, now: number = Date.now()): number {
  return Math.max(1, Math.round((Date.parse(iso) - now) / 60_000));
}
