import type { StatusFrame } from './frames';

/** One person watching the console: the gateway's viewers, one entry a person (OS5c-3 D3). */
export interface ConsoleViewer {
  /** The person's handle, such as `@mo`. */
  user: string;
  /** One of their connections may type. */
  canType: boolean;
  /** The terminal has their window size (`sizedBy`). */
  sizer: boolean;
}

/** The tooltip of a viewer's avatar (mockup `cnBar`): who, whether they type, whose size it is. */
export function viewerTitle(name: string, viewer: Pick<ConsoleViewer, 'canType' | 'sizer'>) {
  return `${name}: ${viewer.canType ? 'can type' : 'read-only'}${
    viewer.sizer ? '; the terminal has their window size' : ''
  }`;
}

/** The gateway sends one viewer a connection: one a person, and the typing one wins. */
export function viewersOf(status: StatusFrame | undefined): ConsoleViewer[] {
  const people = new Map<string, ConsoleViewer>();
  for (const { user, mode } of status?.viewers ?? []) {
    people.set(user, {
      user,
      canType: mode === 'interactive' || (people.get(user)?.canType ?? false),
      sizer: status?.sizedBy === user,
    });
  }
  return [...people.values()];
}
