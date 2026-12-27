import { lazy, Suspense, type ComponentProps } from 'react';

const IconPopover = lazy(() => import('./IconPopover'));

/** The icon popover loads on first use (WK2b D14); until then the trigger shows on its own. */
export function LazyIconPopover(props: ComponentProps<typeof IconPopover>) {
  return (
    <Suspense fallback={props.trigger}>
      <IconPopover {...props} />
    </Suspense>
  );
}
