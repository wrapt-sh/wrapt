import { Button, Icon } from '@wrapt/ui';
import { X } from 'lucide-react';
import { lazy, Suspense } from 'react';
import type { PagePanel } from '../tree-state';

// Lazy: the diff, the Markdown renderer and the review calls load when the panel first opens (D14).
const AgentEdits = lazy(() => import('./AgentEdits'));

export const PANEL_ID = 'notes-page-panel';

/** Where focus goes when the panel closes: the page menu that opened it. */
const focusMenu = (): void => {
  document.querySelector<HTMLElement>('button[aria-label="Page menu"]')?.focus();
};

/**
 * The page's right side panel (PRD-02 section 6; below the page under 860 px): Agent edits. The
 * page menu opens it; comments live under the title (UI5 D11). It renders only while open, so the
 * review calls load on first use.
 */
export function Sidebar({
  noteKey,
  onClose,
}: {
  noteKey: string;
  panel: PagePanel;
  onClose: () => void;
}) {
  return (
    // Escape closes the panel from anywhere inside it; the close button is the control.
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <aside
      id={PANEL_ID}
      aria-label="Page sidebar"
      className="min-w-0 shrink-0 border-t border-line bg-surface min-[860px]:w-[340px] min-[860px]:overflow-y-auto min-[860px]:border-t-0 min-[860px]:border-l"
      onKeyDown={(event) => {
        if (event.key !== 'Escape' || event.defaultPrevented) return;
        event.preventDefault();
        event.stopPropagation();
        onClose();
        focusMenu();
      }}
    >
      <div className="flex flex-col gap-1 px-4 py-3">
        <div className="flex items-center justify-between">
          <h2 className="text-md font-semibold text-fg">Agent edits</h2>
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label="Close panel"
            className="size-5 min-w-0 text-fg-3"
            onClick={() => {
              onClose();
              focusMenu();
            }}
          >
            <Icon icon={X} size={14} />
          </Button>
        </div>
        <Suspense fallback={<p className="py-2 text-sm text-fg-2">Loading agent edits…</p>}>
          <AgentEdits noteKey={noteKey} />
        </Suspense>
      </div>
    </aside>
  );
}
