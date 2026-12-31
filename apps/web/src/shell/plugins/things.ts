import { usePluginCheck } from './use-plugin-enabled';

/** Something people bring into a message or look for, as a text names it. */
interface Thing {
  one: string;
  many: string;
}

/** What each plugin has: one line a plugin. */
const OF_PLUGIN: Readonly<Record<string, Thing>> = {
  tasks: { one: 'task', many: 'tasks' },
  crm: { one: 'deal', many: 'deals' },
  notes: { one: 'note', many: 'notes' },
  meetings: { one: 'meeting', many: 'meetings' },
  directory: { one: 'company', many: 'companies' },
};

/** What every Wrapt has: a text names it when none of the plugins it asks for is here. */
const OWN: readonly Thing[] = [
  { one: 'thread', many: 'threads' },
  { one: 'loop', many: 'loops' },
];

/** The things of `plugins` that this Wrapt has, so that no text names one of a missing plugin. */
export function useThings(
  plugins: readonly string[] = ['tasks', 'crm', 'notes', 'meetings'],
): readonly Thing[] {
  const isOn = usePluginCheck();
  const here = plugins.filter(isOn).flatMap((plugin) => OF_PLUGIN[plugin] ?? []);
  return here.length > 0 ? here : OWN;
}

/** Words as a list in a sentence: "task, deal, note or meeting". */
export function listed(words: readonly string[], last: 'and' | 'or'): string {
  if (words.length < 2) return words.join('');
  return `${words.slice(0, -1).join(', ')} ${last} ${words.at(-1) ?? ''}`;
}

/** "a task, deal, note or meeting". */
export const anyOf = (things: readonly Thing[]): string =>
  `a ${listed(
    things.map((thing) => thing.one),
    'or',
  )}`;
