export interface WallClock {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  second?: number;
}
export interface SnoozePreset {
  id: 'later_today' | 'tomorrow' | 'next_week';
  label: string;
  until: Date;
  display: string;
}
const DAY = 86400_000;
function formatter(timeZone: string) {
  return new Intl.DateTimeFormat('en-GB', {
    timeZone,
    calendar: 'gregory',
    numberingSystem: 'latn',
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hourCycle: 'h23',
  });
}
function wallParts(date: Date, format: Intl.DateTimeFormat): Required<WallClock> {
  const parts = Object.fromEntries(format.formatToParts(date).map((p) => [p.type, p.value]));
  return {
    year: Number(parts.year),
    month: Number(parts.month),
    day: Number(parts.day),
    hour: Number(parts.hour),
    minute: Number(parts.minute),
    second: Number(parts.second),
  };
}
function stamp(wall: WallClock): number {
  const date = new Date(0);
  date.setUTCFullYear(wall.year, wall.month - 1, wall.day);
  date.setUTCHours(wall.hour, wall.minute, wall.second ?? 0, 0);
  return date.getTime();
}
/** Compatible disambiguation: first instant in an overlap; a gap shifts forward by the gap size. */
export function wallClockToInstant(wall: WallClock, timeZone: string): Date {
  const target = stamp(wall),
    format = formatter(timeZone),
    offsets = new Set<number>();
  if (!Number.isFinite(target)) throw new RangeError('Invalid local time');
  // Sample both sides even for full-day transitions; never assume a one-hour DST change.
  for (let hours = -48; hours <= 48; hours += 6) {
    const instant = target + hours * 3600_000;
    offsets.add(stamp(wallParts(new Date(instant), format)) - instant);
  }
  const candidates = [...offsets].map((offset) => ({
    instant: target - offset,
    local: stamp(wallParts(new Date(target - offset), format)),
  }));
  const exact = candidates
    .filter((c) => c.local === target)
    .sort((a, b) => a.instant - b.instant)[0];
  if (exact) return new Date(exact.instant);
  const later = candidates
    .filter((c) => c.local > target)
    .sort((a, b) => a.local - b.local || a.instant - b.instant)[0];
  if (!later) throw new RangeError('Cannot resolve local time');
  return new Date(later.instant);
}
export function withinSnoozeLimit(until: Date, now: Date): boolean {
  const delta = until.getTime() - now.getTime();
  return Number.isFinite(delta) && delta > 0 && delta <= 90 * DAY;
}
export function snoozePresets(
  now: Date,
  timeZone: string,
  workingDays: readonly number[],
): SnoozePreset[] {
  if (
    !Number.isFinite(now.getTime()) ||
    workingDays.length === 0 ||
    workingDays.some((d) => !Number.isInteger(d) || d < 1 || d > 7)
  )
    throw new RangeError('Use ISO working days 1 to 7 and a valid date');
  const today = wallParts(now, formatter(timeZone));
  const localDate = new Date(stamp({ ...today, hour: 0, minute: 0, second: 0 }));
  const isoDay = localDate.getUTCDay() || 7;
  let tomorrow = 1;
  while (!workingDays.includes(((isoDay + tomorrow - 1) % 7) + 1)) tomorrow++;
  const atNine = (days: number): Date => {
    const date = new Date(localDate.getTime() + days * DAY);
    return wallClockToInstant(
      {
        year: date.getUTCFullYear(),
        month: date.getUTCMonth() + 1,
        day: date.getUTCDate(),
        hour: 9,
        minute: 0,
      },
      timeZone,
    );
  };
  const presets: Omit<SnoozePreset, 'display'>[] = [
    { id: 'later_today', label: 'Later today', until: new Date(now.getTime() + 3 * 3600_000) },
    { id: 'tomorrow', label: 'Tomorrow', until: atNine(tomorrow) },
    { id: 'next_week', label: 'Next week', until: atNine(8 - isoDay) },
  ];
  return presets
    .filter((p) => withinSnoozeLimit(p.until, now))
    .map((p) => ({ ...p, display: formatSnoozeTime(p.until, timeZone) }));
}

/** Shared by the menu and its success toast, in the profile's time zone. */
export function formatSnoozeTime(until: Date | string, timeZone?: string): string {
  return new Intl.DateTimeFormat('en-GB', {
    ...(timeZone ? { timeZone } : {}),
    weekday: 'short',
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
    timeZoneName: 'short',
  }).format(typeof until === 'string' ? new Date(until) : until);
}
