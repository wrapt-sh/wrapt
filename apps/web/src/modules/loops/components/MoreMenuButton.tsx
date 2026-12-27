import { Button, Icon } from '@wrapt/ui';
import { MoreHorizontal } from 'lucide-react';
import { lazy, Suspense, useEffect, useRef, useState } from 'react';
import type { LoopMenuAction, LoopMenuItems } from './MoreMenu';

const loadMenu = () => import('./MoreMenu');
const MoreMenu = lazy(loadMenu);

/**
 * The header's overflow button. Base UI's menu loads on first use: hovering or focusing the button
 * warms it, a click opens it once loaded. A menu closed without a choice returns focus to the
 * button (the Notes page menu's pattern).
 */
export function MoreMenuButton({
  items,
  onAction,
}: {
  items: LoopMenuItems;
  onAction: (action: LoopMenuAction) => void;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLButtonElement>(null);
  const refocus = useRef(false);
  const chose = useRef(false);
  useEffect(() => {
    if (open || !refocus.current) return;
    refocus.current = false;
    ref.current?.focus({ preventScroll: true });
  }, [open]);
  const warm = () => {
    void loadMenu();
  };
  const button = (live: boolean) => (
    <Button
      ref={ref}
      size="icon"
      aria-haspopup="menu"
      aria-label="More actions"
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
      <Icon icon={MoreHorizontal} size={15} />
    </Button>
  );
  if (!open) return button(true);
  return (
    <Suspense fallback={button(false)}>
      <MoreMenu
        trigger={button(false)}
        items={items}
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
