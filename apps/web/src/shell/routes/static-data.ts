import type { NavTab } from '@/shell/nav/model';

declare module '@tanstack/react-router' {
  interface StaticDataRouteOption {
    /** The view title of a shell route (view bar, document title, announcements). */
    title?: string;
    /** The icon name of a shell route's view bar (see `frame/icons.ts`). */
    icon?: string;
    /** The tabs a shell route shows in the view bar (the Inbox's six, for example). */
    tabs?: readonly NavTab[];
    /** The id of the tab that is current when the path is none of the tabs' (`/inbox` is `all`). */
    defaultTab?: string;
  }
}

export {};
