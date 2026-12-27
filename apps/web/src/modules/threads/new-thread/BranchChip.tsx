import { Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Check, ChevronDown, GitBranch } from 'lucide-react';
import { useEffect, useId, useState, type ReactNode } from 'react';
import { branchesQuery } from '../api';
import { START_FROM_UNSUPPORTED, canStartFromBranch, type DraftProps } from './draft';
import {
  Faint,
  META_CHIP,
  OPT,
  POP,
  PopFoot,
  PopHead,
  PopSearch,
  WIDTH,
  WithError,
} from './popover-parts';

const DEBOUNCE_MS = 200;

/** The base branch of each repo of the project, once each, in the project's order. */
const basesOf = (repos: readonly { base_branch: string }[]): string[] => [
  ...new Set(repos.map((r) => r.base_branch)),
];

/**
 * The branch chip (mockup `branchChip`): the branch the thread starts from. Empty means each
 * repo's base branch; the search lists the branches of the project's threads and offers a typed
 * name. Disabled while the runner's machines cannot start from a branch (threads-composer E6).
 */
export function BranchChip({ draft, change, options, project, error }: DraftProps): ReactNode {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState('');
  const [searched, setSearched] = useState('');
  const hint = useId();
  const supported = canStartFromBranch(draft, options, project);
  const bases = basesOf(project?.repos ?? []);
  const label = draft.baseBranch ?? (bases.length > 0 ? bases.join(' · ') : 'no repos');
  useEffect(() => {
    const timer = setTimeout(() => {
      setSearched(q.trim());
    }, DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [q]);
  const found = useQuery({
    ...branchesQuery(project?.slug, searched),
    enabled: open && supported,
    placeholderData: (previous) => previous,
  });
  const typed = q.trim();
  const others = (found.data?.branches ?? []).filter((b) => !bases.includes(b));
  const known = [...bases, ...(found.data?.bases ?? []), ...others].some(
    (b) => b.toLowerCase() === typed.toLowerCase(),
  );
  // Offer the typed name once the search for it came back and found no such branch.
  const offerTyped = typed !== '' && searched === typed && !found.isFetching && !known;
  const pick = (name: string | undefined): void => {
    change({ baseBranch: name });
    setOpen(false);
  };
  if (!supported)
    return (
      <WithError error={error}>
        <button
          type="button"
          disabled
          title={START_FROM_UNSUPPORTED}
          aria-describedby={hint}
          className={META_CHIP}
        >
          <Icon icon={GitBranch} size={15} />
          <span>Branch from:</span>
          <b className="truncate font-mono">{label}</b>
        </button>
        <span id={hint} className="sr-only">
          {START_FROM_UNSUPPORTED}
        </span>
      </WithError>
    );
  return (
    <WithError error={error}>
      <Popover
        open={open}
        onOpenChange={(next) => {
          setOpen(next);
          if (next) {
            setQ('');
            setSearched('');
          }
        }}
      >
        <PopoverTrigger className={META_CHIP} title="The branch the thread starts from">
          <Icon icon={GitBranch} size={15} />
          <span>Branch from:</span>
          <b className="truncate font-mono">{label}</b>
          <Icon icon={ChevronDown} size={13} className="text-fg-3" />
        </PopoverTrigger>
        <PopoverContent
          side="top"
          align="start"
          aria-label="Branch from"
          className={`${WIDTH.wide} ${POP}`}
        >
          <PopSearch
            label="Search branches"
            placeholder="Search branches"
            value={q}
            onChange={setQ}
          />
          <button
            type="button"
            className={`${OPT} items-start`}
            aria-pressed={draft.baseBranch === undefined}
            onClick={() => {
              pick(undefined);
            }}
          >
            <span className="flex min-w-0 flex-1 flex-col gap-px">
              <span>Each repo’s base branch</span>
              <span className="truncate font-mono text-sm text-fg-3">
                {bases.join(' · ') || 'No repos'}
              </span>
            </span>
            {draft.baseBranch === undefined ? <Icon icon={Check} size={14} /> : null}
          </button>
          {others.length > 0 ? <PopHead>Other branches</PopHead> : null}
          {others.map((b) => (
            <button
              key={b}
              type="button"
              className={OPT}
              aria-pressed={draft.baseBranch === b}
              onClick={() => {
                pick(b);
              }}
            >
              <Icon icon={GitBranch} size={14} className="text-fg-2" />
              <span className="min-w-0 flex-1 truncate font-mono">{b}</span>
              {draft.baseBranch === b ? <Icon icon={Check} size={14} /> : null}
            </button>
          ))}
          {offerTyped ? (
            <button
              type="button"
              className={OPT}
              onClick={() => {
                pick(typed);
              }}
            >
              <Icon icon={GitBranch} size={14} className="text-fg-2" />
              <span className="min-w-0 flex-1 truncate">
                Use “<span className="font-mono">{typed}</span>”
              </span>
            </button>
          ) : null}
          {found.isError ? <Faint>Could not load the branches.</Faint> : null}
          <PopFoot>
            The thread works on a new branch made from this one in every repo that has it, and from
            the base branch elsewhere. The header shows its name once the thread starts.
          </PopFoot>
        </PopoverContent>
      </Popover>
    </WithError>
  );
}
