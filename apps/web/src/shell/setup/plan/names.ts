/** The server's longest names: a person's (`display_name`) and the Wrapt's own (a team's name). */
export const PERSON_NAME_MAX = 100;
export const TEAM_NAME_MAX = 80;

/**
 * What is wrong with a name, or `null`. The same rules as the server's, which counts characters
 * (not UTF-16 units) and refuses control characters.
 */
export function nameProblem(name: string, max: number, empty: string): string | null {
  const text = name.trim();
  if (text === '') return empty;
  if (Array.from(text).length > max) return `Use at most ${String(max)} characters.`;
  if (/\p{Cc}/u.test(text)) return 'Use letters, numbers and signs only.';
  return null;
}

export const personNameProblem = (name: string) =>
  nameProblem(name, PERSON_NAME_MAX, 'Type your name.');
export const teamNameProblem = (name: string) =>
  nameProblem(name, TEAM_NAME_MAX, "Type your team's name.");
