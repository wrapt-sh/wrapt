import type { SetupProperty } from '@/shell/sdk/setup';

export type Policy = Pick<SetupProperty['consent_policy'], 'default_mode' | 'modes'>;
type Mode = Policy['default_mode'];

/** The strictest first: where a mode is not certain, the server takes the stricter one. */
const MODES: readonly Mode[] = ['consent_required', 'exempt_measurement', 'full'];

const NAMES: Readonly<Record<string, string>> = {
  EEA: 'Europe',
  UK: 'the UK',
  GB: 'the UK',
  CH: 'Switzerland',
  US: 'the US',
};
const FIRST = Object.values(NAMES);
const countries = new Intl.DisplayNames('en', { type: 'region' });
const listed = new Intl.ListFormat('en-GB');

const rank = (name: string) => (FIRST.includes(name) ? FIRST.indexOf(name) : FIRST.length);

/**
 * What the browser does before the consent call, where the server can tell a visitor's country: one
 * sentence for each mode of the policy, the default last.
 */
export function waitsLine({ default_mode, modes }: Policy): string {
  const places = new Map<string, Mode>();
  for (const [key, mode] of Object.entries(modes)) {
    // A table of countries does not know California, so all of the US gets the strictest mode of
    // the country and its states.
    const [code = key] = key.split('-');
    const name = NAMES[code] ?? countries.of(code) ?? code;
    const country = code === key ? mode : (modes[code] ?? default_mode);
    const before = places.get(name) ?? country;
    places.set(name, MODES.indexOf(mode) < MODES.indexOf(before) ? mode : before);
  }
  const used = new Set([default_mode, ...places.values()]);
  if (used.size === 1 && used.has('consent_required'))
    return 'The browser sends nothing before this call.';

  const named = MODES.filter((mode) => used.has(mode) && mode !== default_mode);
  let waited = false;
  return [...named, default_mode]
    .map((mode, i) => {
      const names = [...places.keys()]
        .filter((name) => places.get(name) === mode)
        .sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
      const all = mode === default_mode ? [...names, 'elsewhere'] : names;
      const where = names.length === 0 ? 'Elsewhere' : `In ${listed.format(all)}`;
      const does = {
        consent_required: 'waits for this call',
        exempt_measurement: `counts without cookies until ${waited ? 'then' : 'this call'}`,
        full: 'counts at once',
      }[mode];
      waited ||= mode === 'consent_required';
      return `${where} ${i === 0 ? 'the browser' : 'it'} ${does}.`;
    })
    .join(' ');
}
