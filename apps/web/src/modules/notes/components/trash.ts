/** Pages stay in the trash this many days (PRD-02, WK2a D4). */
export const TRASH_DAYS = 30;

const DAY_MS = 86_400_000;

/** Whole days left before the purge; 0 once the 30 days are over. */
export function daysLeft(deletedAt: string, now: number = Date.now()): number {
  const deleted = Date.parse(deletedAt);
  if (Number.isNaN(deleted)) return TRASH_DAYS;
  return Math.max(0, TRASH_DAYS - Math.floor((now - deleted) / DAY_MS));
}
