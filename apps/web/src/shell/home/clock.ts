import { useEffect, useMemo, useState } from 'react';
import { useShellServices } from '@/shell/services';
import type { HomeSourceClock } from '@/shell/sdk/manifest';

/*
 * The day on Home (plan E9, E10, E13): the person's local date in their time zone (preferences,
 * else profile, else the device), which every source and the dismissals use, so "today" and
 * "until tomorrow" mean the same day everywhere on the screen.
 */

/** The IANA zone Intl knows: `zone` when it is one, else the device's. */
function knownZone(zone: string | null | undefined): string {
  const device = Intl.DateTimeFormat().resolvedOptions().timeZone;
  if (!zone) return device;
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: zone });
    return zone;
  } catch {
    return device;
  }
}

/** `at` as the local date `YYYY-MM-DD` in `timeZone`. */
export function localDate(at: Date, timeZone: string): string {
  const parts = new Intl.DateTimeFormat('en-CA', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(at);
  const part = (type: string) => parts.find((p) => p.type === type)?.value ?? '';
  return `${part('year')}-${part('month')}-${part('day')}`;
}

/** The calendar day after `date` (`YYYY-MM-DD`). */
export function nextDate(date: string): string {
  const day = new Date(`${date}T00:00:00Z`);
  day.setUTCDate(day.getUTCDate() + 1);
  return day.toISOString().slice(0, 10);
}

/** How often Home looks whether the person's day has changed (Home left open across midnight). */
const DAY_CHECK_MS = 60_000;

/**
 * The person's day and time zone. It moves to the next day by itself while Home stays open: every
 * minute, and at once when the page comes back to the front.
 */
export function useHomeClock(): HomeSourceClock {
  const { bootstrap } = useShellServices();
  const timeZone = knownZone(bootstrap.preferences.time_zone ?? bootstrap.user.timezone);
  const [today, setToday] = useState(() => localDate(new Date(), timeZone));
  useEffect(() => {
    const refresh = (): void => {
      setToday(localDate(new Date(), timeZone));
    };
    refresh();
    const timer = setInterval(refresh, DAY_CHECK_MS);
    document.addEventListener('visibilitychange', refresh);
    return () => {
      clearInterval(timer);
      document.removeEventListener('visibilitychange', refresh);
    };
  }, [timeZone]);
  return useMemo(() => ({ today, timeZone }), [today, timeZone]);
}
