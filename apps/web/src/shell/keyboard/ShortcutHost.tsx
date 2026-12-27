import { Suspense, useState } from 'react';
import { createRetryableLazy, LazyBoundary } from '../frame/LazyBoundary';
import { GlobalShortcuts } from './GlobalShortcuts';
import { useHelpStore } from './help-store';
import { SequenceHint } from './SequenceHint';

// The help sheet carries the Base UI Dialog; it loads the first time it is asked for.
const HelpSheet = createRetryableLazy(() => import('./HelpSheet'));

/**
 * Mounts the help sheet once it has been asked for, and keeps it mounted so the dialog can
 * animate out. Before that the sheet and the Dialog parts are not even downloaded.
 */
export function HelpSheetHost() {
  const open = useHelpStore((s) => s.open);
  const [requested, setRequested] = useState(open);
  if (open && !requested) setRequested(true);
  if (!requested) return null;
  return (
    <LazyBoundary floating onReload={HelpSheet.reset}>
      <Suspense fallback={null}>
        <HelpSheet />
      </Suspense>
    </LazyBoundary>
  );
}

/** The shell's keyboard layer inside the app frame: global bindings, the hint and the help sheet. */
export function ShortcutHost() {
  return (
    <>
      <GlobalShortcuts />
      <SequenceHint />
      <HelpSheetHost />
    </>
  );
}
