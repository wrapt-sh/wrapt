import { lazy, Suspense, type ComponentProps } from 'react';

// Base UI's dialog and popover machinery is about 65 KB gzip; each dialog loads when it first
// opens, so none of it is in a notes route chunk (WK2b D14). All are mounted only while open.
const AttachPageDialogImpl = lazy(() => import('./AttachPageDialog'));
const MoveDialogImpl = lazy(() => import('./MoveDialog'));
const NewPageDialogImpl = lazy(() => import('./NewPageDialog'));
const NewSpaceDialogImpl = lazy(() => import('./NewSpaceDialog'));
const ShareDialogImpl = lazy(() => import('./ShareDialog'));

export function MoveDialog(props: ComponentProps<typeof MoveDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <MoveDialogImpl {...props} />
    </Suspense>
  );
}
export function NewPageDialog(props: ComponentProps<typeof NewPageDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <NewPageDialogImpl {...props} />
    </Suspense>
  );
}
export function NewSpaceDialog(props: ComponentProps<typeof NewSpaceDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <NewSpaceDialogImpl {...props} />
    </Suspense>
  );
}
export function ShareDialog(props: ComponentProps<typeof ShareDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <ShareDialogImpl {...props} />
    </Suspense>
  );
}
export function AttachPageDialog(props: ComponentProps<typeof AttachPageDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <AttachPageDialogImpl {...props} />
    </Suspense>
  );
}
