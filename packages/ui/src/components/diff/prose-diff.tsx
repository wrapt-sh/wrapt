import { useRef, useState, useSyncExternalStore, type KeyboardEvent, type ReactNode } from 'react';
import { cn } from '../../lib/cn';
import { Button } from '../button';
import { ChangeMark } from './change-mark';
import { wordDiff, type WordDiffPart } from './word-diff';

export interface ProseDiffProps {
  before: string;
  after: string;
  layout?: 'inline' | 'side-by-side';
  label?: string;
  className?: string;
  renderPreview?: (markdown: string) => ReactNode;
}

const WIDE_VIEWPORT = '(min-width: 860px)';
function subscribeViewport(onChange: () => void): () => void {
  const media = window.matchMedia(WIDE_VIEWPORT);
  media.addEventListener('change', onChange);
  return () => {
    media.removeEventListener('change', onChange);
  };
}
const isWide = (): boolean => window.matchMedia(WIDE_VIEWPORT).matches;
const serverViewport = (): boolean => false;

function Parts({ parts }: { parts: WordDiffPart[] }) {
  return parts.map((part, index) =>
    part.removed || part.added ? (
      <ChangeMark key={index} kind={part.removed ? 'removed' : 'added'} focusable>
        {part.value}
      </ChangeMark>
    ) : (
      <span key={index}>{part.value}</span>
    ),
  );
}

/** Markdown source with semantic changes. The optional rendered preview belongs to the host. */
export function ProseDiff({
  before,
  after,
  layout = 'inline',
  label = 'Text changes',
  className,
  renderPreview,
}: ProseDiffProps) {
  const region = useRef<HTMLDivElement>(null);
  const [preview, setPreview] = useState(false);
  const wide = useSyncExternalStore(subscribeViewport, isWide, serverViewport);
  const result = wordDiff(before, after);
  const fallback = result.kind === 'fallback';
  const columns = fallback || (layout === 'side-by-side' && wide);
  const textClass = 'min-w-0 whitespace-pre-wrap break-words font-mono text-sm leading-relaxed';

  function navigate(event: KeyboardEvent<HTMLDivElement>): void {
    if (
      event.defaultPrevented ||
      event.altKey ||
      event.ctrlKey ||
      event.metaKey ||
      event.shiftKey ||
      (event.key !== 'n' && event.key !== 'p')
    )
      return;
    if (
      event.target instanceof Element &&
      event.target.closest(
        'input, textarea, select, [contenteditable]:not([contenteditable="false"])',
      )
    )
      return;
    const changes = Array.from(
      region.current?.querySelectorAll<HTMLElement>('del[tabindex="-1"], ins[tabindex="-1"]') ?? [],
    );
    if (changes.length === 0) return;
    event.preventDefault();
    const current = changes.findIndex(
      (change) => change === document.activeElement || change.contains(document.activeElement),
    );
    const next =
      current < 0
        ? event.key === 'n'
          ? 0
          : changes.length - 1
        : (current + (event.key === 'n' ? 1 : -1) + changes.length) % changes.length;
    changes[next]?.focus();
  }

  const parts = result.kind === 'words' ? result.parts : [];
  return (
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- ADR-0027 requires n/p navigation within the focused diff region.
    <div
      ref={region}
      data-slot="prose-diff"
      data-layout={columns ? (wide ? 'side-by-side' : 'stacked') : 'inline'}
      role="region"
      aria-label={label}
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- ADR-0027 makes the diff region a keyboard navigation entry point.
      tabIndex={0}
      onKeyDown={navigate}
      className={cn('min-w-0 rounded-sm border border-line bg-surface p-3 text-fg', className)}
    >
      {renderPreview ? (
        <div className="mb-3 flex justify-end">
          <Button
            size="sm"
            aria-pressed={preview}
            onClick={() => {
              setPreview((shown) => !shown);
            }}
          >
            Preview
          </Button>
        </div>
      ) : null}
      {preview && renderPreview ? (
        renderPreview(after)
      ) : (
        <>
          {fallback ? (
            <p className="mb-3 text-sm text-fg-2">Too many changes to compare word by word</p>
          ) : null}
          {columns ? (
            <div
              data-slot="diff-columns"
              className={cn('grid gap-4', wide ? 'grid-cols-2' : 'grid-cols-1')}
            >
              <div role="group" aria-label="Before" className="min-w-0">
                <div aria-hidden="true" className="mb-2 text-sm font-medium text-fg-2">
                  Before
                </div>
                <div data-slot="diff-text" className={textClass}>
                  {fallback ? (
                    <ChangeMark kind="removed" focusable>
                      {before}
                    </ChangeMark>
                  ) : (
                    <Parts parts={parts.filter((part) => !part.added)} />
                  )}
                </div>
              </div>
              <div role="group" aria-label="After" className="min-w-0">
                <div aria-hidden="true" className="mb-2 text-sm font-medium text-fg-2">
                  After
                </div>
                <div data-slot="diff-text" className={textClass}>
                  {fallback ? (
                    <ChangeMark kind="added" focusable>
                      {after}
                    </ChangeMark>
                  ) : (
                    <Parts parts={parts.filter((part) => !part.removed)} />
                  )}
                </div>
              </div>
            </div>
          ) : (
            <div data-slot="diff-text" className={textClass}>
              <Parts parts={parts} />
            </div>
          )}
        </>
      )}
    </div>
  );
}
