/**
 * What a setup made so far, in this browser and until it ends. A setup that creates its site or
 * app at the first question would otherwise take it for one that was there before, and not be
 * shown again to a person who left in the middle: adding the tag to a site can take a day.
 */
const KEY = 'wrapt.setups-started';

type Notes = Readonly<Record<string, string>>;

const isNotes = (value: unknown): value is Notes =>
  typeof value === 'object' &&
  value !== null &&
  Object.values(value).every((v) => typeof v === 'string');

function read(): Record<string, unknown> {
  try {
    const all: unknown = JSON.parse(localStorage.getItem(KEY) ?? '{}');
    return typeof all === 'object' && all !== null ? { ...all } : {};
  } catch {
    // Blocked, or something else stands there: the setup then starts over.
    return {};
  }
}

function write(all: Record<string, unknown>): void {
  try {
    if (Object.keys(all).length === 0) localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, JSON.stringify(all));
  } catch {
    // Full or blocked: as above.
  }
}

const nameOf = (project: string, module: string) => `${project}/${module}`;

export function startedSetup(project: string, module: string): Notes {
  const notes = read()[nameOf(project, module)];
  return isNotes(notes) ? notes : {};
}

/** Adds to what is kept; the module decides the names. */
export function noteStarted(project: string, module: string, notes: Notes): void {
  write({
    ...read(),
    [nameOf(project, module)]: { ...startedSetup(project, module), ...notes },
  });
}

export function endStarted(project: string, module: string): void {
  const all = read();
  write(Object.fromEntries(Object.entries(all).filter(([k]) => k !== nameOf(project, module))));
}
