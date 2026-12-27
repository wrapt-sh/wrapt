import { Button, Icon } from '@wrapt/ui';
import { MoreHorizontal } from 'lucide-react';
import { lazy, Suspense, useEffect, useRef, useState } from 'react';
import type { AgentPolicy } from '../types';
import type { PageAction } from './PageMenu';

const loadMenu = () => import('./PageMenu');
const PageMenu = lazy(loadMenu);

/**
 * The page header's menu button. Base UI's menu loads on first use (WK2b D14): hovering or focusing
 * the button warms it, a click opens it once loaded. A menu closed without a choice returns focus
 * to the button.
 */
export function PageMenuButton({
  writable,
  movable,
  disabledReason,
  policy,
  effective,
  inherited,
  onAction,
  onPolicy,
}: {
  writable: boolean;
  movable: boolean | null;
  disabledReason: string | null;
  policy: AgentPolicy | null;
  effective: AgentPolicy;
  inherited: AgentPolicy;
  onAction: (action: PageAction) => void;
  onPolicy: (policy: AgentPolicy | null) => void;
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
      variant="ghost"
      size="icon-sm"
      aria-haspopup="menu"
      aria-label="Page menu"
      className="size-6 min-w-0 text-fg-3 hover:text-fg"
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
      <PageMenu
        trigger={button(false)}
        writable={writable}
        movable={movable}
        disabledReason={disabledReason}
        policy={policy}
        effective={effective}
        inherited={inherited}
        onAction={(action) => {
          chose.current = true;
          onAction(action);
        }}
        onPolicy={(next) => {
          chose.current = true;
          onPolicy(next);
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
