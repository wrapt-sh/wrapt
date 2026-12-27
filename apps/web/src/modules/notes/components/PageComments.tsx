import { Suspense } from 'react';
import { ActivityStream } from '@/shell/sdk';

/**
 * The page's comments under the title (mockup `.page-comments`, UI5 D11): the shell's comment
 * stream in its `page` placement. It renders only when the page has comments or the composer is
 * open, so a quiet page shows nothing.
 */
export function PageComments({
  noteKey,
  composerOpen,
  initialDraft,
  onComposerClose,
}: {
  noteKey: string;
  composerOpen: boolean;
  initialDraft?: string;
  onComposerClose: () => void;
}) {
  return (
    <Suspense fallback={null}>
      <ActivityStream
        subject={noteKey}
        variant="page"
        composerOpen={composerOpen}
        {...(initialDraft !== undefined ? { initialDraft } : {})}
        onComposerClose={onComposerClose}
      />
    </Suspense>
  );
}
