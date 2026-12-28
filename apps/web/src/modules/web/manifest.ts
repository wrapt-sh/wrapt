import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';

export default defineModule({
  id: 'web',
  plugin: 'web-analytics',
  label: 'Web',
  icon: 'web',
  basePath: '/web',
  // A top-menu item right after Notes (nav.config.ts order; mockup/app.js).
  nav: { placement: 'top', order: 70 },
  gate: { feature: 'web.enabled' },
  // Which site, when it may be measured and how its visits get here (PRD-15 section 5.5). Only a
  // workspace administrator may create a site.
  setup: {
    asks: 'workspace_admin',
    Setup: lazy(() => import('./setup/WebSetup').then((m) => ({ default: m.WebSetup }))),
  },
  // The tracking health alert (B7): a goal or key event far below its weekday baseline.
  inbox: {
    'web.tracking_anomaly': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.TrackingAnomaly })),
    ),
  },
  // An agent's proposed event definition from `web.define_event` (C8, PA-FR-12).
  proposals: {
    'web.event_definition': lazy(() =>
      import('./components/ProposalRenderers').then((m) => ({
        default: m.WebEventDefinitionProposal,
      })),
    ),
  },
  // Admin > Web analytics at `/admin/web.web` (DT5a A11/A12); `ADMIN_HREF` in permissions.ts.
  admin: [
    {
      id: 'web',
      title: 'Web analytics',
      order: 70,
      roles: ['admin'],
      Section: lazy(() =>
        import('./admin/WebAdminSection').then((m) => ({ default: m.WebAdminSection })),
      ),
    },
  ],
});
