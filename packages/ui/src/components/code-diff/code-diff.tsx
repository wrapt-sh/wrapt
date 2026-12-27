import { registerCustomCSSVariableTheme } from '@pierre/diffs';
import { PatchDiff, WorkerPoolContextProvider } from '@pierre/diffs/react';
import { ChevronRight } from 'lucide-react';
import { useId, useState, useSyncExternalStore, type ReactNode } from 'react';
import { cn } from '../../lib/cn';
import { Button } from '../button';
import { SegmentedControl } from '../segmented-control';

export type CodeDiffLayout = 'stacked' | 'split';

export interface CodeDiffProps {
  /** A unified diff of one file. */
  patch: string;
  /** The file's path: names the region and picks the language. */
  path: string;
  /** Stacked by default. Split needs a viewport of 1100 px or more. */
  defaultLayout?: CodeDiffLayout;
  className?: string;
}

/** Diffs with more changed lines than this wait behind a "Load diff" button (ADR-0027). */
export const CODE_DIFF_COLLAPSE_LINES = 3000;
const SPLIT_VIEWPORT = '(min-width: 1100px)';
const THEME = 'wrapt-tokens';

/** Added and removed line counts of a unified diff, ignoring the file header lines. */
export function countChangedLines(patch: string): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  let inHunk = false;
  for (const line of patch.split('\n')) {
    if (line.startsWith('@@')) inHunk = true;
    else if (line.startsWith('diff ')) inHunk = false;
    else if (inHunk && line.startsWith('+')) added += 1;
    else if (inHunk && line.startsWith('-')) removed += 1;
    else if (!inHunk && line.startsWith('+') && !line.startsWith('+++')) added += 1;
    else if (!inHunk && line.startsWith('-') && !line.startsWith('---')) removed += 1;
  }
  return { added, removed };
}

/** Shiki colours come from CSS variables, and these map them (and the diff surface) to app tokens. */
const SYNTAX_DEFAULTS = {
  foreground: 'var(--fg)',
  background: 'var(--surface)',
  'token-constant': 'var(--warn-ink)',
  'token-string': 'var(--good-ink)',
  'token-comment': 'var(--fg-3)',
  'token-keyword': 'var(--accent-ink)',
  'token-parameter': 'var(--fg-2)',
  'token-function': 'var(--s1)',
  'token-string-expression': 'var(--good-ink)',
  'token-punctuation': 'var(--fg-2)',
  'token-link': 'var(--accent-ink)',
};

const HOST_CSS = `:host {
  --diffs-bg: var(--surface);
  --diffs-fg: var(--fg);
  --diffs-font-family: var(--mono);
  --diffs-font-size: 11.5px;
  --diffs-line-height: 18px;
  --diffs-fg-number-override: var(--fg-2);
  --diffs-bg-buffer-override: var(--sunken);
  --diffs-bg-context-override: var(--surface);
  --diffs-bg-context-gutter-override: var(--sunken);
  --diffs-bg-separator-override: var(--sunken);
  --diffs-addition-color-override: var(--good-ink);
  --diffs-deletion-color-override: var(--bad-ink);
  --diffs-modified-color-override: var(--s1);
  --diffs-bg-addition-override: color-mix(in oklab, var(--surface) 86%, var(--good));
  --diffs-bg-addition-number-override: color-mix(in oklab, var(--surface) 80%, var(--good));
  --diffs-bg-deletion-number-override: color-mix(in oklab, var(--surface) 82%, var(--bad));
  --diffs-bg-deletion-override: color-mix(in oklab, var(--surface) 88%, var(--bad));
  --diffs-token-foreground: var(--fg);
}`;

let themeRegistered = false;
function ensureTheme(): void {
  if (themeRegistered) return;
  themeRegistered = true;
  registerCustomCSSVariableTheme(THEME, SYNTAX_DEFAULTS);
}

function subscribeViewport(onChange: () => void): () => void {
  const media = window.matchMedia(SPLIT_VIEWPORT);
  media.addEventListener('change', onChange);
  return () => {
    media.removeEventListener('change', onChange);
  };
}
const isWide = (): boolean => window.matchMedia(SPLIT_VIEWPORT).matches;
const serverViewport = (): boolean => false;

/** The syntax highlighter runs in workers where the browser has them. */
function createWorker(): Worker {
  return new Worker(new URL('@pierre/diffs/worker/worker.js', import.meta.url), {
    type: 'module',
  });
}
const POOL_OPTIONS = { workerFactory: createWorker, poolSize: 2 };
const HIGHLIGHTER_OPTIONS = { theme: THEME };

function WithWorkers({ children }: { children: ReactNode }) {
  if (typeof Worker === 'undefined') return children;
  return (
    <WorkerPoolContextProvider poolOptions={POOL_OPTIONS} highlighterOptions={HIGHLIGHTER_OPTIONS}>
      {children}
    </WorkerPoolContextProvider>
  );
}

/**
 * One file's changes from a unified diff, syntax highlighted. Import it only from lazily loaded
 * code: it pulls in the highlighter. Added and removed lines carry a `+` or `-` marker as text,
 * and the header button folds the diff.
 */
export function CodeDiff({ patch, path, defaultLayout = 'stacked', className }: CodeDiffProps) {
  ensureTheme();
  const bodyId = useId();
  const [open, setOpen] = useState(true);
  const [layout, setLayout] = useState<CodeDiffLayout>(defaultLayout);
  const [loaded, setLoaded] = useState(false);
  const wide = useSyncExternalStore(subscribeViewport, isWide, serverViewport);
  const { added, removed } = countChangedLines(patch);
  const total = added + removed;
  const tooBig = total > CODE_DIFF_COLLAPSE_LINES && !loaded;
  const split = layout === 'split' && wide;

  return (
    <div
      role="region"
      aria-label={`Changes in ${path}`}
      data-slot="code-diff"
      className={cn('overflow-hidden rounded-lg border border-line bg-surface text-fg', className)}
    >
      <div className="flex items-center gap-2 border-b border-line bg-sunken pr-2">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={bodyId}
          onClick={() => {
            setOpen((value) => !value);
          }}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 px-2.5 py-1.5 text-left"
        >
          <ChevronRight
            aria-hidden="true"
            className={cn('size-3.5 shrink-0 text-fg-3 transition-transform', open && 'rotate-90')}
          />
          <span className="min-w-0 truncate font-mono text-xs">{path}</span>
          <span className="shrink-0 font-mono text-xs text-good-ink">{`+${String(added)}`}</span>
          <span className="shrink-0 font-mono text-xs text-bad-ink">{`−${String(removed)}`}</span>
        </button>
        <SegmentedControl
          label="Diff layout"
          value={layout}
          onValueChange={setLayout}
          className="max-[1099px]:hidden"
          options={[
            { value: 'stacked', label: 'Stacked' },
            { value: 'split', label: 'Split' },
          ]}
        />
      </div>
      <div id={bodyId} hidden={!open}>
        {!open ? null : tooBig ? (
          <div className="flex items-center gap-3 px-3 py-3 text-sm text-fg-2">
            <span>{`${total.toLocaleString('en-US')} changed lines`}</span>
            <Button
              size="sm"
              onClick={() => {
                setLoaded(true);
              }}
            >
              Load diff
            </Button>
          </div>
        ) : (
          <WithWorkers>
            <PatchDiff
              patch={patch}
              disableWorkerPool={typeof Worker === 'undefined'}
              options={{
                theme: THEME,
                themeType: 'system',
                diffStyle: split ? 'split' : 'unified',
                diffIndicators: 'classic',
                disableFileHeader: true,
                overflow: 'scroll',
                unsafeCSS: HOST_CSS,
              }}
            />
          </WithWorkers>
        )}
      </div>
    </div>
  );
}
