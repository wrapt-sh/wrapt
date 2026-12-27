import { notFound, redirect } from '@tanstack/react-router';

/** TanStack Router's control flow throws plain objects; the lint rule is waived here only. */
export function throwNotFound(): never {
  // eslint-disable-next-line @typescript-eslint/only-throw-error -- router control flow
  throw notFound();
}

export interface RedirectTarget {
  /** A route pattern of the app, for example `/tasks/$ref`. Checked by the router at runtime. */
  to: string;
  params?: Record<string, string> | undefined;
  search?: Record<string, unknown> | undefined;
  hash?: string | undefined;
  /** History state of the new entry. */
  state?: Record<string, unknown> | undefined;
}

/** Throws a replace-redirect to a dynamic target (module routes are not known to the types). */
export function throwReplaceRedirect(target: RedirectTarget): never {
  // eslint-disable-next-line @typescript-eslint/only-throw-error -- router control flow
  throw redirect({ ...target, replace: true } as unknown as Parameters<typeof redirect>[0]);
}
