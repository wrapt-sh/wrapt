import { lazy } from 'react';

/** The parts of the SDK that load when a screen first shows them. */

// Unused SDK slots must be tree-shaken, including their preload import closures.
export const ActivityStream = /* @__PURE__ */ lazy(() =>
  import('../comments/ActivityStream').then((m) => ({ default: m.ActivityStream })),
);
export const EditorWarmup = /* @__PURE__ */ lazy(() =>
  import('../editor/EditorWarmup').then((module) => ({ default: module.EditorWarmup })),
);
export const Backlinks = /* @__PURE__ */ lazy(() =>
  import('../links/Backlinks').then((m) => ({ default: m.Backlinks })),
);
export const SavedViewMenu = /* @__PURE__ */ lazy(() =>
  import('../views/SavedViewMenu').then((module) => ({ default: module.SavedViewMenu })),
);
export const PeoplePicker = /* @__PURE__ */ lazy(() =>
  import('../people/PeoplePicker').then((module) => ({ default: module.PeoplePicker })),
);

export async function searchPeople(q: string, signal: AbortSignal) {
  const { searchPeople } = await import('../people/search');
  return searchPeople(q, signal);
}
