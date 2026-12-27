import { useRouter } from '@tanstack/react-router';
import type { CurrentUser } from './user';

/** The signed-in user: `{ id, name, handle, role }` from bootstrap (plus data classes for the mock resolver). */
export function useCurrentUser(): CurrentUser {
  // The router context, as UI3's components do: the SDK must not import `services.ts` statically.
  return useRouter().options.context.shell.user;
}
