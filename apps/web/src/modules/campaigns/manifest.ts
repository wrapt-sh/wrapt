import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { campaignQuery } from './api';

export default defineModule({
  id: 'campaigns',
  plugin: 'campaigns',
  label: 'Campaigns',
  icon: 'campaigns',
  basePath: '/campaigns',
  // The last top-menu item, after CRM (nav.config.ts order). The list route's views (List,
  // Board, Calendar, Portfolio) are search-param tabs drawn by the shell's ViewBarSlot, so the
  // manifest declares no `tabs` (plan R3).
  nav: { placement: 'top', order: 120 },
  gate: { feature: 'campaigns.enabled' },
  refs: [
    {
      prefix: 'MC',
      kind: 'campaign',
      collection: 'campaigns',
      route: (ref) => ({ to: '/campaigns/$key', params: { key: ref } }),
      entityQuery: campaignQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.CampaignChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.CampaignHoverCard }))),
      peekRendersTitle: true,
      Peek: lazy(() => import('./peek').then((m) => ({ default: m.CampaignPeek }))),
    },
  ],
  search: { campaign: lazy(() => import('./search')) },
  // The company currency (with the rows in another currency) and the template editor: admins only.
  admin: [
    {
      id: 'settings',
      title: 'Campaigns',
      order: 65,
      roles: ['admin'],
      Section: lazy(() =>
        import('./admin/CampaignsAdminSection').then((m) => ({
          default: m.CampaignsAdminSection,
        })),
      ),
    },
  ],
  commands: () => [
    {
      id: 'campaigns.new',
      title: 'New campaign',
      keywords: ['create', 'add', 'campaign', 'marketing', 'launch'],
      href: '/campaigns?new=1',
    },
    {
      id: 'campaigns.open',
      title: 'Open campaigns',
      keywords: ['campaigns', 'marketing', 'board', 'list'],
      href: '/campaigns',
    },
  ],
});
