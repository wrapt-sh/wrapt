/**
 * `@wrapt/plugin-web-sdk/ui`: the UI kit. Its two heavy parts, more than half of all that the app
 * shares with plugins, load when a screen first shows them.
 */
import type { CodeDiffProps, MarkdownProps } from '@wrapt/ui';
import { lazy, Suspense } from 'react';

export * from '@wrapt/ui';

const TheCodeDiff = lazy(() => import('./CodeDiff'));
const TheMarkdown = lazy(() => import('./Markdown'));

export function CodeDiff(props: CodeDiffProps) {
  return (
    <Suspense fallback={null}>
      <TheCodeDiff {...props} />
    </Suspense>
  );
}

export function Markdown(props: MarkdownProps) {
  return (
    <Suspense fallback={null}>
      <TheMarkdown {...props} />
    </Suspense>
  );
}
