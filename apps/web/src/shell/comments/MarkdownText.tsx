import { Component, lazy, Suspense, type ReactNode } from 'react';

// The parser loads where a body is shown, not with the screen that contains the component.
const loadView = () => import('./MarkdownView');
const MarkdownView = lazy(loadView);

// After first paint, when the browser is idle, fetch the renderer so a body rarely waits for it.
if (typeof window !== 'undefined') {
  const preload = (): void => {
    void loadView().catch(() => undefined);
  };
  // Browsers only: where there is no idle callback (jsdom) the chunk loads when first needed.
  if ('requestIdleCallback' in window) window.requestIdleCallback(preload);
}

/** The text itself if the renderer's chunk fails: readable, never blank. */
function PlainText({ markdown }: { markdown: string }) {
  return <div className="whitespace-pre-wrap">{markdown}</div>;
}

/**
 * While the renderer loads: the same text drawn invisibly through a pseudo-element, so the space is
 * held, nothing flashes, and the text is not in the DOM for anyone to read or query twice.
 */
function Placeholder({ markdown }: { markdown: string }) {
  return (
    <div
      aria-hidden="true"
      data-text={markdown}
      className="invisible whitespace-pre-wrap before:content-[attr(data-text)]"
    />
  );
}

/** A chunk that fails to load leaves the plain text; it must not take the screen down. */
class RendererBoundary extends Component<
  { fallback: ReactNode; children: ReactNode },
  { failed: boolean }
> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override render() {
    return this.state.failed ? this.props.fallback : this.props.children;
  }
}

/** D16: chips use only the ref and label present in the author's Markdown. */
export function MarkdownText({
  markdown,
  refs,
  chip,
}: {
  markdown: string;
  /** Only these refs become chips; any other `[[X]]` is plain text. Absent: every valid ref. */
  refs?: readonly string[] | undefined;
  /** Draws a chip its own way (Ask's mockup chips); the shell's `EntityChip` by default. */
  chip?: ((ref: string, label: string | undefined) => ReactNode) | undefined;
}) {
  const plain = <PlainText markdown={markdown} />;
  return (
    <RendererBoundary fallback={plain}>
      <Suspense fallback={<Placeholder markdown={markdown} />}>
        <MarkdownView markdown={markdown} refs={refs} chip={chip} />
      </Suspense>
    </RendererBoundary>
  );
}
