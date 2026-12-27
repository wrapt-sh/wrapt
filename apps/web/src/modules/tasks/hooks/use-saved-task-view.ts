import { useQuery } from '@tanstack/react-query';
import { useEffect, useRef, useState } from 'react';
import { savedTaskViewsQuery } from '../api';
import { restoreSavedView } from '../query/request';
import type { SavedTaskView } from '../types';
import { taskSearchSchema, type ChangeTaskSearch, type TaskSearch } from './task-search';

function savedSearch(saved: SavedTaskView): TaskSearch {
  const { url } = restoreSavedView(saved);
  return taskSearchSchema.parse({
    ...url,
    builtin: url.builtin ?? undefined,
    props: url.props?.join(','),
    suggested: url.suggested ? 1 : undefined,
  });
}

export function useSavedTaskView(search: TaskSearch, onChange: ChangeTaskSearch) {
  const views = useQuery({ ...savedTaskViewsQuery(), enabled: Boolean(search.saved) });
  const selected = views.data?.items.find((view) => view.id === search.saved);
  const [restored, setRestored] = useState<{
    id: string;
    source: TaskSearch;
    search: TaskSearch;
  }>();
  const applied = useRef<typeof restored>(undefined);
  // A bare saved link restores everything; an already expanded URL keeps its explicit edits.
  let hydration = restored;
  if (selected && restored?.id !== selected.id) {
    hydration = {
      id: selected.id,
      source: search,
      search: {
        ...savedSearch(selected),
        ...Object.fromEntries(Object.entries(search).filter(([, value]) => value !== undefined)),
      },
    };
    setRestored(hydration);
  } else if (!search.saved && restored) {
    hydration = undefined;
    setRestored(undefined);
  }
  const effective = hydration?.source === search ? hydration.search : search;
  useEffect(() => {
    if (!hydration || hydration.source !== search || applied.current === hydration) return;
    applied.current = hydration;
    onChange(hydration.search);
  }, [search, hydration, onChange]);
  return {
    search: effective,
    selected,
    ready: !search.saved || selected !== undefined,
    error: search.saved
      ? (views.error ??
        (views.isSuccess && !selected ? new Error('Saved view is unavailable.') : null))
      : null,
    retry: views.refetch,
    apply: (saved: SavedTaskView) => {
      onChange({ ...savedSearch(saved), type: undefined, owner: undefined });
    },
  };
}
