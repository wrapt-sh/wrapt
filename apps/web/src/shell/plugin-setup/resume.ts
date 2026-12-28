/**
 * The question a setup is at, for a page that loads again in the middle of it: access to a data
 * class counts from the next page on, and confirming a sign-in leaves the page. Per tab and per
 * address, and dropped when the setup is left.
 */
const KEY = 'wrapt.setup-step';
const SEPARATOR = '\n';

const store = (): Storage | null => {
  try {
    return globalThis.sessionStorage;
  } catch {
    // A blocked storage: the setup then starts at its first question again.
    return null;
  }
};

export function rememberStep(id: string): void {
  try {
    store()?.setItem(KEY, `${window.location.pathname}${SEPARATOR}${id}`);
  } catch {
    // Full or blocked: as above.
  }
}

export function rememberedStep(): string | undefined {
  const [path, id] = store()?.getItem(KEY)?.split(SEPARATOR) ?? [];
  return path === window.location.pathname ? id : undefined;
}

let kept = false;

/**
 * The person goes somewhere from the question and comes back to it (a job handed to an agent), so
 * leaving the setup the next time does not drop it.
 */
export function keepStep(): void {
  kept = true;
}

export function forgetStep(): void {
  if (!kept) store()?.removeItem(KEY);
  kept = false;
}
