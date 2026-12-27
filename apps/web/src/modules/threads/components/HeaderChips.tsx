import { Icon } from '@wrapt/ui';
import { GitBranch } from 'lucide-react';
import { notify } from '@/shell/sdk';
import type { Thread } from '../types';

/**
 * Copies `text` and says so in a toast; when the clipboard refuses, the toast shows `fallback`
 * (the text itself) so the person can copy it by hand (mockup `th-copybranch`, `th-connect`).
 */
export async function copyWithToast(text: string, done: string, fallback: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    notify({ title: done });
  } catch {
    notify({ title: fallback });
  }
}

/**
 * The look of a header chip (mockup `.pill.th-hchip`): the branch chip, `PrChip` and
 * `ChangesChip`.
 */
export const CHIP =
  'inline-flex h-5 max-w-60 min-w-0 items-center gap-1.25 rounded-sm bg-sunken px-2 text-xs font-medium whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)] outline-offset-2 hover:bg-hover hover:text-fg focus-visible:bg-hover focus-visible:text-fg focus-visible:outline-2 focus-visible:outline-accent';

/** The branches the thread's repos work on, first-seen order, each once. */
export function threadBranches(thread: Pick<Thread, 'repos'>): string[] {
  return [...new Set(thread.repos.map((r) => r.branch))];
}

/** The branch chip (mockup `.th-branch`): the branch in mono; a click copies it. */
export function BranchChip({ thread }: { thread: Pick<Thread, 'repos'> }) {
  const branches = threadBranches(thread);
  const first = branches[0];
  if (first === undefined) return null;
  const more = branches.length - 1;
  const title =
    more > 0 ? `Branches: ${branches.join(', ')}: click to copy` : `Branch ${first}: click to copy`;
  return (
    <button
      type="button"
      title={title}
      aria-label={more > 0 ? `Branch ${first} and ${String(more)} more` : `Branch ${first}`}
      className={`${CHIP} min-w-18 flex-[0_4_auto] cursor-pointer`}
      onClick={() => {
        void copyWithToast(first, `Copied ${first}`, first);
      }}
    >
      <Icon icon={GitBranch} size={12} className="flex-none" />
      <span className="truncate font-mono">{first}</span>
      {more > 0 ? <span className="flex-none text-fg-3">+{more}</span> : null}
    </button>
  );
}
