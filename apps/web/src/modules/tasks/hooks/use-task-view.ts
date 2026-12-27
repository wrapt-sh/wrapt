import { useMemo, useState } from 'react';
import { parse } from '../query/dsl';
import { buildRequest, restoreSavedView, type TaskUrlState } from '../query/request';
import type { BuiltInView, SavedTaskView } from '../types';
import { PROPERTIES, type TaskSearch } from './task-search';
import { useViewerZone } from './use-viewer-zone';
import { groupUrl } from '../model/groups';

export function useTaskView(search: TaskSearch, builtin: BuiltInView, saved?: SavedTaskView) {
  const [lastValid, setLastValid] = useState('');
  const parsed = parse(search.q ?? '');
  const q = 'error' in parsed ? lastValid : (search.q ?? '');
  if (!('error' in parsed) && q !== lastValid) setLastValid(q);
  const zone = useViewerZone();
  const [now] = useState(() => new Date());
  const view =
    builtin.id === 'suggested'
      ? 'list'
      : (search.view ?? (builtin.layout.view === 'list' ? 'list' : 'board'));
  const url = useMemo(
    (): TaskUrlState => ({
      q,
      view,
      builtin:
        search.builtin ??
        (saved ? (saved.layout.base_view ?? null) : builtin.id === 'all_tasks' ? null : builtin.id),
      ...(search.type ? { type: search.type } : {}),
      ...(search.owner ? { owner: search.owner } : {}),
      group:
        builtin.id === 'suggested'
          ? 'none'
          : groupUrl(search.group ?? builtin.query.group_by?.field ?? 'status'),
      order: search.order ?? restoreSavedView(builtin).url.order ?? 'priority',
      done: search.done ?? builtin.layout.completed_window ?? '14d',
      suggested: Boolean(search.suggested) || (!saved && Boolean(builtin.layout.include_suggested)),
      ...(search.saved ? { saved: search.saved } : {}),
      props: search.props === undefined ? [...PROPERTIES] : search.props.split(',').filter(Boolean),
    }),
    [search, q, view, builtin, saved],
  );
  const request = useMemo(
    () => buildRequest({ builtin, ...(saved ? { saved } : {}), url, viewer: { now, zone } }),
    [builtin, saved, url, now, zone],
  );
  const countsRequest = useMemo(() => {
    const withoutType = { ...url };
    delete withoutType.type;
    return buildRequest({
      builtin,
      ...(saved ? { saved } : {}),
      url: withoutType,
      viewer: { now, zone },
    });
  }, [builtin, saved, url, now, zone]);
  return {
    view,
    request,
    countsRequest,
    now,
    zone,
    viewState: {
      url: { ...url, done: search.done ?? builtin.layout.completed_window ?? '14d' },
      savedCondition: saved ? (restoreSavedView(saved).savedCondition ?? null) : null,
    },
    properties: url.props ?? [...PROPERTIES],
    order: url.order ?? 'priority',
    display: {
      ...search,
      view,
      group: url.group as TaskSearch['group'],
      order: url.order,
      done: url.done,
    },
  };
}
