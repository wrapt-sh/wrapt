import type { EditorHostServices } from '@wrapt/editor';
import { Suspense } from 'react';
import { EditorWarmup } from '@/shell/sdk';

/** Warm the shared editor at idle when a task description is available. */
export function DescriptionEditorWarmup({ services }: { services: EditorHostServices }) {
  return (
    <Suspense fallback={null}>
      <EditorWarmup preset="description" services={services} />
    </Suspense>
  );
}
