import { parseProgress, serializeProgress, type SetupProgress } from '../plan/plan';

/** Where the answers wait for a reload. The tab's own storage: it ends with the tab. */
export const PROGRESS_KEY = 'wrapt.setup.plan';

/** The answers of this tab, or `null`. Never a secret: the plan has no place for one. */
export function readProgress(): SetupProgress | null {
  try {
    return parseProgress(window.sessionStorage.getItem(PROGRESS_KEY));
  } catch {
    return null;
  }
}

export function keepProgress(progress: SetupProgress): void {
  try {
    window.sessionStorage.setItem(PROGRESS_KEY, serializeProgress(progress));
  } catch {
    // No storage: a reload asks the questions again.
  }
}

export function forgetProgress(): void {
  try {
    window.sessionStorage.removeItem(PROGRESS_KEY);
  } catch {
    // Nothing to forget.
  }
}
