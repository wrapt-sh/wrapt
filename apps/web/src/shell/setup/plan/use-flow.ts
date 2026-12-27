import { useState } from 'react';
import { nextScreen, previousScreen } from './flow';
import type { ScreenId } from './plan';
import type { ScreenNav } from './screens/types';
import { SCREEN_LABEL } from './words';

export interface FlowState {
  screen: ScreenId;
  /** Opens a screen and remembers that the person was on the one before. */
  open: (to: ScreenId) => void;
  next: () => void;
  /** Back, Continue and the dots, as every screen takes them. */
  nav: ScreenNav;
  /** How far the person is, 0 to 1; `part` is how much of the open screen is done. */
  progress: (part?: number) => number;
}

/**
 * Where the person is in the questions, for the browser and for the desktop app. A dot opens a
 * screen again only while every answer before it still stands.
 */
export function useFlow(
  flow: readonly ScreenId[],
  first: { screen: ScreenId; cameTo?: ScreenId },
  answered: (id: ScreenId) => boolean,
): FlowState {
  const [screen, setScreen] = useState(first.screen);
  const [visited, setVisited] = useState<ReadonlySet<ScreenId>>(
    () => new Set(flow.slice(0, Math.max(0, flow.indexOf(first.cameTo ?? first.screen)))),
  );
  const open = (to: ScreenId) => {
    setVisited((now) => new Set(now).add(screen));
    setScreen(to);
  };
  const next = () => {
    const to = nextScreen(flow, screen);
    if (to !== null) open(to);
  };
  const before = previousScreen(flow, screen);
  return {
    screen,
    open,
    next,
    nav: {
      onNext: next,
      onBack:
        before === null
          ? undefined
          : () => {
              open(before);
            },
      dots: {
        current: screen,
        items: flow.map((id, position) => ({
          id,
          label: SCREEN_LABEL[id],
          visited:
            visited.has(id) &&
            flow.slice(0, position).every((earlier) => visited.has(earlier) && answered(earlier)),
        })),
        onGo: (id) => {
          open(id as ScreenId);
        },
      },
    },
    progress: (part = 0) =>
      flow.length < 2 ? 0 : (Math.max(0, flow.indexOf(screen)) + part) / (flow.length - 1),
  };
}
