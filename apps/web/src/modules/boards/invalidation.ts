import type { Query } from '@tanstack/react-query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for the Boards module (PF-08, ADR-0021 §5a). The templates and the
 * person's shortcuts are not refreshed by every board write; only a write of their own, or a write
 * that can change a template board, invalidates them (the templates also age out after ten
 * minutes, for another session's change). Every other write invalidates the rest of
 * the module and leaves them alone.
 */

/** Never refreshed by time: the template pickers and the shortcut overrides. */
const STATIC_AUX = new Set(['templates', 'frame-templates', 'shortcuts']);

const inModule = (q: Query): boolean => q.queryKey[0] === 'boards';

/** `['boards', 'aux', 'templates' | 'frame-templates' | 'shortcuts', ...]`. */
export const isStaticBoardsQuery = (q: Query): boolean =>
  inModule(q) && q.queryKey[1] === 'aux' && STATIC_AUX.has(String(q.queryKey[2]));

/** The templates (board and frame pickers). */
export const isTemplatesQuery = (q: Query): boolean =>
  inModule(q) &&
  q.queryKey[1] === 'aux' &&
  (q.queryKey[2] === 'templates' || q.queryKey[2] === 'frame-templates');

/** Every Boards query: for writes that can change a template board (delete, rename, restore). */
export const invalidateAllBoards = (): void => {
  void invalidateQueries({ predicate: inModule });
};

/** Every Boards query except the static ones: for writes that cannot touch a template. */
export const invalidateBoardData = (): void => {
  void invalidateQueries({ predicate: (q) => inModule(q) && !isStaticBoardsQuery(q) });
};

/** The Boards lists only (`['boards', 'list', ...]`): the open marks. */
export const invalidateBoardLists = (): Promise<void> =>
  invalidateQueries({ predicate: (q) => inModule(q) && q.queryKey[1] === 'list' });

/** The auxiliary queries other than the static ones (members, folders, versions). */
export const invalidateBoardAux = (): void => {
  void invalidateQueries({
    predicate: (q) => inModule(q) && q.queryKey[1] === 'aux' && !isStaticBoardsQuery(q),
  });
};

/**
 * The template pickers only: a write that can change a template board (rename, delete, archive,
 * restore, save as a template) calls this next to `invalidateBoardData`, which already refreshes
 * the lists (one invalidation per query, so a refetch is not restarted twice).
 */
export const invalidateBoardTemplates = (): void => {
  void invalidateQueries({ predicate: isTemplatesQuery });
};

/** Version aux queries (`versions`, `version`): the history of one board. */
const isVersionsQuery = (q: Query): boolean =>
  inModule(q) &&
  q.queryKey[1] === 'aux' &&
  (q.queryKey[2] === 'versions' || q.queryKey[2] === 'version');

/**
 * After a version restore (or a failed one, which may have saved the safety version first): the
 * boards (entity and lists), their versions and the template pickers (the board may be a
 * template). Members, folders, shortcuts and viewers cannot change.
 */
export const invalidateBoardsAfterRestore = (): void => {
  void invalidateQueries({
    predicate: (q) =>
      inModule(q) &&
      (q.queryKey[1] === 'entity' ||
        q.queryKey[1] === 'list' ||
        isVersionsQuery(q) ||
        isTemplatesQuery(q)),
  });
};
