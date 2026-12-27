import { lazyRouteComponent, stripSearchParams } from '@tanstack/react-router';
import { throwNotFound } from './control-flow';
import { INBOX_TABS, inboxSearchSchema, type InboxSearch, type InboxTab } from './search-params';

export {
  INBOX_TABS,
  INBOX_MODULES,
  inboxSearchSchema,
  type InboxSearch,
  type InboxTab,
} from './search-params';

const TAB_LABELS: Record<InboxTab, string> = {
  all: 'All',
  needs_action: 'Needs action',
  mentions: 'Mentions',
  review: 'Review',
  done: 'Done',
  snoozed: 'Snoozed',
};

/** The Inbox's tabs, shown in the view bar (plan 4.3). */
export const INBOX_VIEW_TABS = INBOX_TABS.map((id) => ({
  id,
  label: TAB_LABELS[id],
  to: `/inbox/${id}`,
}));

const component = lazyRouteComponent(() => import('@/shell/inbox/InboxScreen'), 'InboxScreen');
const search = {
  middlewares: [
    stripSearchParams<InboxSearch & { peek?: string | undefined }>({
      item: undefined,
      group: undefined,
      unread: undefined,
      class: undefined,
      severity: undefined,
      module: undefined,
      view: undefined,
      loop: undefined,
      scope: undefined,
      state: undefined,
      kind: undefined,
      target: undefined,
      source: undefined,
    }),
  ],
};

/** `/inbox` */
export const inboxRouteOptions = {
  component,
  validateSearch: inboxSearchSchema,
  search,
  staticData: { title: 'Inbox', icon: 'inbox', tabs: INBOX_VIEW_TABS, defaultTab: 'all' },
};

/** `/inbox/$tab`: an unknown tab is not found. */
export const inboxTabRouteOptions = {
  component,
  validateSearch: inboxSearchSchema,
  search,
  staticData: { title: 'Inbox', icon: 'inbox', tabs: INBOX_VIEW_TABS, defaultTab: 'all' },
  beforeLoad: ({ params }: { params: { tab: string } }) => {
    if (!(INBOX_TABS as readonly string[]).includes(params.tab)) throwNotFound();
  },
};
