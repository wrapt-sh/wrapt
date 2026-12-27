import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { meetingQuery } from './api';

export default defineModule({
  id: 'meetings',
  label: 'Meetings',
  icon: 'meetings',
  basePath: '/meetings',
  // A top-menu item after Tasks (nav.config.ts order, SHL-FR-01).
  nav: { placement: 'top', order: 30 },
  gate: { feature: 'meetings.enabled' },
  // The mockup's sub-tabs of the Meetings view bar; "Action items" carries the "N new" count.
  tabs: [
    { id: 'calls', label: 'Calls', to: '/meetings', order: 10 },
    {
      id: 'actions',
      label: 'Action items',
      to: '/meetings/actions',
      order: 20,
      Count: lazy(() => import('./nav-count')),
    },
    { id: 'recorder', label: 'Recorder', to: '/meetings/recorder', order: 30 },
  ],
  refs: [
    {
      prefix: 'M',
      kind: 'meeting',
      collection: 'meetings',
      route: (ref) => ({ to: '/meetings/$key', params: { key: ref } }),
      entityQuery: meetingQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.MeetingChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.MeetingHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.MeetingPeek }))),
    },
  ],
  homeSuggestions: lazy(() => import('./home/suggestions')),
  search: { meeting: lazy(() => import('./search')) },
  inbox: {
    'meetings.recording_failed': lazy(() =>
      import('./inbox').then((m) => ({ default: m.RecordingFailed })),
    ),
    'meetings.connect_calendar': lazy(() =>
      import('./inbox').then((m) => ({ default: m.ConnectCalendar })),
    ),
  },
  commands: () => [
    {
      id: 'meetings.calls',
      title: 'Meetings',
      keywords: ['calls', 'recordings'],
      href: '/meetings',
    },
    {
      id: 'meetings.actions',
      title: 'Action items from meetings',
      keywords: ['follow up', 'tasks'],
      href: '/meetings/actions',
    },
    {
      id: 'meetings.recorder',
      title: 'Meetings recorder',
      keywords: ['granola', 'calendar', 'rules'],
      href: '/meetings/recorder',
    },
  ],
});
