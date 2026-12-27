import { lazy } from 'react';
import { defineModule, type Command } from '@/shell/sdk';
import { threadQuery, useLaunchAvailability } from './api';

export default defineModule({
  id: 'threads',
  label: 'Threads',
  icon: 'threads',
  basePath: '/threads',
  nav: { placement: 'top', order: 40 },
  navIndicator: lazy(() => import('./nav-indicator')),
  gate: { feature: 'threads.enabled' },
  homeSuggestions: lazy(() => import('./home/suggestions')),
  homeLive: lazy(() => import('./home/live')),
  // Home's Start a thread (plan E1, E16); the shell's Ask is priority 1 (HL6).
  launch: [
    {
      id: 'thread',
      label: 'Start a thread',
      priority: 2,
      inputLabel: 'Describe the work',
      placeholder:
        'Describe the work for the agent. Type [[ to bring in a task, deal, note or meeting.',
      useAvailability: useLaunchAvailability,
      Controls: lazy(() => import('./launch/ThreadLaunchControls')),
    },
  ],
  refs: [
    {
      prefix: 'TH',
      kind: 'thread',
      collection: 'threads',
      route: (ref) => ({ to: '/threads/$key', params: { key: ref } }),
      entityQuery: threadQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.ThreadChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.ThreadHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.ThreadPeek }))),
    },
  ],
  // The task's agent threads and the field that starts one (PRD-01 TSK-FR-44).
  taskExtras: {
    Agents: lazy(() => import('./launch/TaskAgents').then((m) => ({ default: m.TaskAgents }))),
  },
  inbox: {
    'threads.waiting_for_reply': lazy(() =>
      import('./inbox').then((m) => ({ default: m.WaitingForReply })),
    ),
    'threads.approval_requested': lazy(() =>
      import('./inbox').then((m) => ({ default: m.ApprovalRequested })),
    ),
    'threads.failed': lazy(() => import('./inbox').then((m) => ({ default: m.Failed }))),
    'threads.handover_requested': lazy(() =>
      import('./inbox').then((m) => ({ default: m.HandoverRequested })),
    ),
    'threads.ttl_warning': lazy(() => import('./inbox').then((m) => ({ default: m.TtlWarning }))),
    'threads.bucket_unhealthy': lazy(() =>
      import('./inbox').then((m) => ({ default: m.BucketUnhealthy })),
    ),
    'threads.containment': lazy(() => import('./inbox').then((m) => ({ default: m.Containment }))),
  },
  search: { thread: lazy(() => import('./search')) },
  admin: [
    {
      id: 'settings',
      title: 'Threads',
      order: 10,
      roles: ['admin'],
      group: 'agents',
      Section: lazy(() =>
        import('./admin/ThreadSettingsSection').then((m) => ({
          default: m.ThreadSettingsSection,
        })),
      ),
    },
    {
      id: 'skills',
      title: 'Skills',
      order: 25,
      roles: ['admin'],
      group: 'agents',
      Section: lazy(() =>
        import('./admin/SkillsSection').then((m) => ({ default: m.SkillsSection })),
      ),
    },
    {
      id: 'pool',
      title: 'Account pool',
      order: 30,
      roles: ['admin'],
      group: 'agents',
      Section: lazy(() => import('./admin/PoolSection').then((m) => ({ default: m.PoolSection }))),
    },
    {
      id: 'runners',
      title: 'Runners',
      order: 31,
      roles: ['admin'],
      group: 'agents',
      Section: lazy(() =>
        import('./admin/RunnersSection').then((m) => ({ default: m.RunnersSection })),
      ),
    },
  ],
  commands: (): readonly Command[] => [
    {
      id: 'threads.new',
      title: 'New thread',
      keywords: ['create', 'start', 'agent'],
      shortcut: 'c',
      href: '/threads?new=1',
    },
    {
      id: 'threads.pool',
      title: 'Open account pool',
      keywords: ['accounts', 'seats', 'capacity'],
      // The pool is an Admin section: only admins are offered the command (ADR-0026, 2026-10-26).
      when: (ctx) => ctx.user.role === 'admin',
      href: '/admin/threads.pool',
    },
  ],
});
