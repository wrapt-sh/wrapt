import { StatusGlyph } from '@wrapt/ui';
import { createElement, lazy } from 'react';
import { defineModule, type ChipIconProps } from '@/shell/sdk';
import { companyQuery, dealQuery, personQuery } from './api';

// The stage glyph of a company or deal chip: the stage key is the chip state.
const stages = {
  inbound: ['backlog', 'Inbound'],
  contacted: ['todo', 'Contacted'],
  demo: ['doing', 'Demo'],
  pilot: ['review', 'Pilot'],
  won: ['done', 'Won'],
  lost: ['canceled', 'Lost'],
} as const;

const StageChipIcon = ({ status }: ChipIconProps) => {
  const [glyph, label] =
    status && Object.hasOwn(stages, status)
      ? stages[status as keyof typeof stages]
      : stages.inbound;
  return createElement(StatusGlyph, { status: glyph, label, size: 12 });
};

// A company or a deal opens the company drawer, which renders its own title and header extras.
const peek = () => import('./components/CompanyDrawer').then((m) => ({ default: m.CompanyDrawer }));
const peekHeader = () =>
  import('./components/CompanyPeekHeader').then((m) => ({ default: m.CompanyPeekHeader }));

export default defineModule({
  id: 'crm',
  label: 'CRM',
  icon: 'crm',
  basePath: '/crm',
  // The last top-menu item (ADR-0026, nav.config.ts order); `g c` is the shell's.
  nav: { placement: 'top', order: 110 },
  tabs: [
    { id: 'pipeline', label: 'Pipeline', to: '/crm', order: 10 },
    {
      id: 'companies',
      label: 'Companies',
      to: '/crm/companies',
      order: 20,
      Count: lazy(() =>
        import('./components/TabCounts').then((m) => ({ default: m.CompaniesCount })),
      ),
    },
    {
      id: 'contacts',
      label: 'Contacts',
      to: '/crm/people',
      order: 30,
      Count: lazy(() =>
        import('./components/TabCounts').then((m) => ({ default: m.ContactsCount })),
      ),
    },
    {
      id: 'signals',
      label: 'Signals',
      to: '/crm/signals',
      order: 40,
      Count: lazy(() =>
        import('./components/TabCounts').then((m) => ({ default: m.SignalsCount })),
      ),
    },
  ],
  gate: { feature: 'crm.enabled' },
  // Where deal values come from: asked once per project, when somebody first opens the CRM there.
  setup: {
    asks: 'project_admin',
    Setup: lazy(() => import('./setup/CrmSetup').then((m) => ({ default: m.CrmSetup }))),
  },
  refs: [
    {
      prefix: 'C',
      kind: 'company',
      collection: 'companies',
      route: (ref) => ({ to: '/crm/companies/$key', params: { key: ref } }),
      entityQuery: companyQuery,
      ChipIcon: StageChipIcon,
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.CompanyHoverCard }))),
      Peek: lazy(peek),
      PeekHeaderExtras: lazy(peekHeader),
      peekRendersTitle: true,
    },
    {
      prefix: 'P',
      kind: 'person',
      collection: 'people',
      route: (ref) => ({ to: '/crm/people/$key', params: { key: ref } }),
      entityQuery: personQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.PersonChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.PersonHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.PersonPeek }))),
    },
    {
      prefix: 'D',
      kind: 'deal',
      collection: 'deals',
      route: (ref) => ({ to: '/crm/deals/$key', params: { key: ref } }),
      entityQuery: dealQuery,
      ChipIcon: StageChipIcon,
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.DealHoverCard }))),
      // A deal opens its company's drawer with that deal selected (S3).
      Peek: lazy(peek),
      PeekHeaderExtras: lazy(peekHeader),
      peekRendersTitle: true,
    },
  ],
  homeSuggestions: lazy(() => import('./home/suggestions')),
  search: {
    company: lazy(() => import('./search')),
    person: lazy(() => import('./search')),
    deal: lazy(() => import('./search')),
  },
  inbox: {
    'crm.deal_assigned': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.DealAssigned })),
    ),
    'crm.no_next_action': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.NoNextAction })),
    ),
    'crm.company_suggested': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.CompanySuggested })),
    ),
    'crm.signal': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.Signal })),
    ),
    'crm.signal_folded': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.SignalFolded })),
    ),
  },
  proposals: {
    'crm.field': lazy(() =>
      import('./components/ProposalRenderers').then((m) => ({ default: m.CrmFieldProposal })),
    ),
    'crm.deal_close': lazy(() =>
      import('./components/ProposalRenderers').then((m) => ({ default: m.CrmDealCloseProposal })),
    ),
    'crm.create': lazy(() =>
      import('./components/ProposalRenderers').then((m) => ({ default: m.CrmCreateProposal })),
    ),
    'crm.merge': lazy(() =>
      import('./components/ProposalRenderers').then((m) => ({ default: m.CrmMergeProposal })),
    ),
  },
  // Where prices come from, the offered Stripe prices and the stage probabilities: admins only
  // (ADR-0111). It is `/admin/crm.pricing`; the nav label stays "CRM" (plan D1).
  admin: [
    {
      id: 'pricing',
      title: 'CRM',
      order: 66,
      roles: ['admin'],
      Section: lazy(() =>
        import('./admin/PricingSection').then((m) => ({ default: m.PricingSection })),
      ),
    },
  ],
  commands: () => [
    {
      id: 'crm.new-company',
      title: 'New company',
      keywords: ['create', 'add', 'lead', 'customer'],
      href: '/crm?new=1',
    },
    {
      id: 'crm.pipeline',
      title: 'Open pipeline',
      keywords: ['deals', 'board', 'sales'],
      href: '/crm',
    },
    { id: 'crm.companies', title: 'Companies', href: '/crm/companies' },
    { id: 'crm.contacts', title: 'Contacts', keywords: ['people'], href: '/crm/people' },
  ],
});
