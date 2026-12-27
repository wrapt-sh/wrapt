import { Button, Icon } from '@wrapt/ui';
import { MoreHorizontal } from 'lucide-react';
import { lazy, Suspense, useEffect, useRef, useState } from 'react';
import type { RowAction } from './row-action';

const loadMenu = () => import('./RowMenu');
const RowMenu = lazy(loadMenu);

/**
 * The tree row's "Page actions" button. Base UI's menu is a large chunk, so it loads on first use
 * (WK2b D14): hovering or focusing the button warms it, a click opens it once loaded. The button
 * keeps `data-row-menu` so the tree's Shift+F10 and ContextMenu keys can click it.
 */
export function RowMenuButton({
  title,
  canWrite,
  canMove,
  disabledReason,
  canUp,
  canDown,
  onAction,
}: {
  title: string;
  canWrite: boolean;
  canMove: boolean | null;
  disabledReason: string | null;
  canUp: boolean;
  canDown: boolean;
  onAction: (action: RowAction) => void;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement>(null);
  // A menu closed without a choice hands focus to the tree (the row's one tab stop); a chosen
  // action (rename, move...) moves focus itself, so the menu never pulls it back to the button.
  const refocus = useRef(false);
  const chose = useRef(false);
  useEffect(() => {
    if (open || !refocus.current) return;
    refocus.current = false;
    ref.current?.closest<HTMLElement>('[role=tree]')?.focus({ preventScroll: true });
  }, [open]);
  const warm = () => {
    void loadMenu();
  };
  const button = (live: boolean) => (
    <Button
      variant="ghost"
      size="icon-sm"
      tabIndex={-1}
      ref={ref}
      className="size-5 min-w-0 text-fg-3 opacity-0 [@media(hover:none)]:opacity-100 group-hover/row:opacity-100 group-data-active/row:opacity-100 group-aria-[current=page]/row:opacity-100 focus-visible:opacity-100 aria-expanded:opacity-100"
      data-row-menu=""
      aria-haspopup="menu"
      aria-label={`Page actions for ${title}`}
      {...(live
        ? {
            onClick: () => {
              setOpen(true);
            },
            onPointerEnter: warm,
            onFocus: warm,
          }
        : {})}
    >
      <Icon icon={MoreHorizontal} size={14} />
    </Button>
  );
  if (!open) return button(true);
  return (
    <Suspense fallback={button(false)}>
      <RowMenu
        trigger={button(false)}
        canWrite={canWrite}
        canMove={canMove}
        disabledReason={disabledReason}
        canUp={canUp}
        canDown={canDown}
        onAction={(action) => {
          chose.current = true;
          onAction(action);
        }}
        onClose={() => {
          refocus.current = !chose.current;
          chose.current = false;
          setOpen(false);
        }}
      />
    </Suspense>
  );
}
