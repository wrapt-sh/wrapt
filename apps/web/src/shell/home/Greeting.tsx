import { useShellServices } from '@/shell/services';

/** The hour (0–23) of `at` in `timeZone`; the device's zone when the name is not one Intl knows. */
function hourIn(at: Date, timeZone: string | null | undefined): number {
  const format = (zone: string | undefined) =>
    new Intl.DateTimeFormat('en-GB', { hour: 'numeric', hourCycle: 'h23', timeZone: zone })
      .formatToParts(at)
      .find((part) => part.type === 'hour')?.value;
  let hour: string | undefined;
  try {
    hour = format(timeZone ?? undefined);
  } catch {
    hour = format(undefined);
  }
  return Number(hour ?? at.getHours());
}

/** Plan E11: 05–12 morning, 12–18 afternoon, otherwise evening. */
export function greetingAt(at: Date, timeZone: string | null | undefined): string {
  const hour = hourIn(at, timeZone);
  if (hour >= 5 && hour < 12) return 'Good morning';
  if (hour >= 12 && hour < 18) return 'Good afternoon';
  return 'Good evening';
}

/**
 * Home's greeting (mockup `.lp-hello`; plan E11, Home Focus D1): "Good morning, Maya" by the hour in
 * the person's time zone. Focus has no summary under it: the counts stand on the row of words at
 * the bottom (PRD-00 SHL-FR-140). Home never names an upcoming meeting.
 */
export function Greeting() {
  const { bootstrap, user } = useShellServices();
  const zone = bootstrap.preferences.time_zone ?? bootstrap.user.timezone;
  const first = user.name.trim().split(/\s+/)[0] ?? '';
  const greeting = greetingAt(new Date(), zone);
  return (
    <div className="lp-hello">
      <h2>{first === '' ? greeting : `${greeting}, ${first}`}</h2>
    </div>
  );
}
