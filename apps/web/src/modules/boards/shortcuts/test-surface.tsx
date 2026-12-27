import type { BoardUi } from '../canvas/board-ui';
import { useBoardShortcuts } from '../canvas/shortcuts';

/**
 * The board's own key bindings (Backspace deletes, Escape deselects), as an open board has them.
 * The test file mocks `@/shell/sdk` with `fakeShortcutSdk` (see `fake-registry.ts`).
 */
export function BoardKeys({ ui }: { ui: BoardUi }) {
  useBoardShortcuts(ui);
  return null;
}
