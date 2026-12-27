/**
 * Releases are `YYYY.MM.DD[.n][+build]` (ADR-0020 version skew, plan D8). Anything else (a bare
 * git SHA, `dev`) does not parse and never counts as outdated, so a development build is never
 * blocked.
 */
export interface ParsedRelease {
  date: [year: number, month: number, day: number];
  /** The same-day counter; 0 when absent. */
  n: number;
}

const RELEASE = /^(\d{4})\.(\d{2})\.(\d{2})(?:\.(\d+))?(?:\+[0-9A-Za-z.-]+)?$/;

export function parseRelease(value: string): ParsedRelease | undefined {
  const match = RELEASE.exec(value);
  if (match === null) return undefined;
  const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])] as const;
  if (month < 1 || month > 12 || day < 1 || day > 31) return undefined;
  return { date: [year, month, day], n: match[4] === undefined ? 0 : Number(match[4]) };
}

/** Negative when `a` is older than `b`; `undefined` when either does not parse. The build suffix is ignored. */
export function compareRelease(a: string, b: string): number | undefined {
  const pa = parseRelease(a);
  const pb = parseRelease(b);
  if (pa === undefined || pb === undefined) return undefined;
  for (let i = 0; i < 3; i += 1) {
    const diff = (pa.date[i] ?? 0) - (pb.date[i] ?? 0);
    if (diff !== 0) return diff;
  }
  return pa.n - pb.n;
}

/** Whether `client` is older than `minClient`. False when either does not parse. */
export function isOutdated(client: string, minClient: string | undefined): boolean {
  if (minClient === undefined) return false;
  const order = compareRelease(client, minClient);
  return order !== undefined && order < 0;
}
