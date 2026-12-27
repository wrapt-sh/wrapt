import { RichTextEditor, type EditorHostServices, type EditorPreset } from '@wrapt/editor';
import { Suspense, useCallback, useEffect, useState } from 'react';

/** The editor entry exposes a lazy component, so a hidden read-only render warms its public chunk. */
export function EditorWarmup({
  preset,
  services,
}: {
  preset: EditorPreset;
  services: EditorHostServices;
}) {
  const [warming, setWarming] = useState(false);
  const finish = useCallback(() => {
    setWarming(false);
  }, []);
  useEffect(() => {
    const start = () => {
      setWarming(true);
    };
    if (typeof window.requestIdleCallback === 'function') {
      const idle = window.requestIdleCallback(start);
      return () => {
        window.cancelIdleCallback(idle);
      };
    }
    const timer = window.setTimeout(start, 2000);
    return () => {
      window.clearTimeout(timer);
    };
  }, []);
  return warming ? (
    <div hidden inert aria-hidden="true">
      <Suspense fallback={null}>
        <RichTextEditor
          preset={preset}
          value=""
          services={services}
          readOnly
          ariaLabel={`${preset} editor preload`}
        />
        <Ready onReady={finish} />
      </Suspense>
    </div>
  ) : null;
}
function Ready({ onReady }: { onReady: () => void }) {
  useEffect(onReady, [onReady]);
  return null;
}
