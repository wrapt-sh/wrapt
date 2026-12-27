import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { auxQueryOptions, moduleRequest, type PlatformPath } from '@/shell/sdk';

/*
 * The person's board shortcut overrides over the generated client paths. Errors are thrown as the
 * data layer's `ApiError`.
 */

const SHORTCUTS = '/api/v1/boards/shortcuts' satisfies PlatformPath;

/** Binding id to chord; a binding that is not here uses its default. */
export interface BoardShortcuts {
  bindings: Readonly<Record<string, string>>;
}

const NONE: Readonly<Record<string, string>> = {};

/** `['boards', 'aux', 'shortcuts', 'me']`: `GET /api/v1/boards/shortcuts`. */
export const shortcutsQuery = () => ({
  ...auxQueryOptions<BoardShortcuts>({
    module: 'boards',
    name: 'shortcuts',
    params: 'me',
    fetch: (signal) => moduleRequest<BoardShortcuts>('GET', SHORTCUTS, { signal }),
  }),
  // PF-08: the dialog's save writes the result into the cache; nothing else changes it.
  staleTime: Infinity,
});

/**
 * `PATCH /api/v1/boards/shortcuts`: replaces the whole map (a binding left out goes back to its
 * default, `{}` resets all). The server checks the grammar and the size, not conflicts.
 */
export async function replaceShortcuts(
  bindings: Readonly<Record<string, string>>,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<BoardShortcuts> {
  return unwrap(
    await moduleRequest<BoardShortcuts>('PATCH', SHORTCUTS, {
      body: { bindings },
      idempotencyKey,
      contentType: 'application/json',
    }),
  );
}

/**
 * The saved overrides; the same empty map while they load or when the read fails, so the board
 * opens with its defaults and its shortcut registration does not change.
 */
export function useBoardShortcutOverrides(): Readonly<Record<string, string>> {
  const query = useQuery(shortcutsQuery());
  return query.data?.bindings ?? NONE;
}
