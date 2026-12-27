import { lazy, Suspense, type ComponentProps } from 'react';

// Base UI's dialog and menu machinery is heavy: each dialog loads when it first opens, so none of
// it is in a Loops route chunk (budgets, as Notes' LazyDialogs). All are mounted only while open.
const LoopDialogImpl = lazy(() => import('./LoopDialog'));
const PauseDialogImpl = lazy(() => import('./PauseDialog'));
const AccessDialogImpl = lazy(() => import('./AccessDialog'));
const VersionsDialogImpl = lazy(() => import('./VersionsDialog'));
const ConfirmDialogImpl = lazy(() => import('./ConfirmDialog'));
const RejectDialogImpl = lazy(() => import('./RejectDialog'));
const BulkAcceptDialogImpl = lazy(() => import('./BulkAcceptDialog'));

export function LoopDialog(props: ComponentProps<typeof LoopDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <LoopDialogImpl {...props} />
    </Suspense>
  );
}
export function PauseDialog(props: ComponentProps<typeof PauseDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <PauseDialogImpl {...props} />
    </Suspense>
  );
}
export function AccessDialog(props: ComponentProps<typeof AccessDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <AccessDialogImpl {...props} />
    </Suspense>
  );
}
export function VersionsDialog(props: ComponentProps<typeof VersionsDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <VersionsDialogImpl {...props} />
    </Suspense>
  );
}
export function ConfirmDialog(props: ComponentProps<typeof ConfirmDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <ConfirmDialogImpl {...props} />
    </Suspense>
  );
}
export function RejectDialog(props: ComponentProps<typeof RejectDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <RejectDialogImpl {...props} />
    </Suspense>
  );
}
export function BulkAcceptDialog(props: ComponentProps<typeof BulkAcceptDialogImpl>) {
  return (
    <Suspense fallback={null}>
      <BulkAcceptDialogImpl {...props} />
    </Suspense>
  );
}
