import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';

/** `stripe:<source>:<customer>` to `/revenue/customers/<source>/<customer>`. */
const customerPath = (ref: string): string | null => {
  const [, source, ...rest] = ref.split(':');
  const customer = rest.join(':');
  return source && customer
    ? `/revenue/customers/${encodeURIComponent(source)}/${encodeURIComponent(customer)}`
    : null;
};

export default defineModule({
  id: 'revenue',
  label: 'Revenue',
  icon: 'revenue',
  basePath: '/revenue',
  // A top-menu item after Web and Product (nav.config.ts order; mockup/app.js).
  nav: { placement: 'top', order: 90 },
  // Whoever connects Stripe and gives access to revenue: a workspace administrator (ADR-0009).
  setup: {
    asks: 'workspace_admin',
    Setup: lazy(() => import('./setup/RevenueSetup').then((m) => ({ default: m.RevenueSetup }))),
  },
  // Customers are `stripe:<source>:<cus_id>`, not a graph prefix (D21): an external ref the
  // shell opens in the peek drawer through the module's own `Peek` (no ledger row, no search kind).
  externalRefs: [
    {
      namespace: 'stripe',
      kind: 'customer',
      Peek: lazy(() => import('./components/CustomerPeek')),
      // The canonical link (`/r/` routes graph refs only); the route redirects to the tab + drawer.
      canonicalPath: customerPath,
    },
  ],
  // `dc:revenue` is checked on the screen ("Revenue hidden"), not here: a gate has no data class.
});
