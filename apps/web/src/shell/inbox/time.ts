// Intl formatters are costly to construct and a list renders two per row, so build each once.
const fullTimeFormats = new Map<string | undefined, Intl.DateTimeFormat>();
const relativeFormat = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });

export function fullTime(value: string, timeZone?: string) {
  let format = fullTimeFormats.get(timeZone);
  if (!format) {
    format = new Intl.DateTimeFormat(undefined, {
      dateStyle: 'medium',
      timeStyle: 'short',
      ...(timeZone ? { timeZone } : {}),
    });
    fullTimeFormats.set(timeZone, format);
  }
  return format.format(new Date(value));
}
export function relativeTime(value: string) {
  const minutes = Math.round((Date.parse(value) - Date.now()) / 60000);
  return Math.abs(minutes) < 60
    ? relativeFormat.format(minutes, 'minute')
    : Math.abs(minutes) < 1440
      ? relativeFormat.format(Math.round(minutes / 60), 'hour')
      : relativeFormat.format(Math.round(minutes / 1440), 'day');
}
