import { createFileRoute, redirect } from '@tanstack/react-router';
import { sourceSearchSchema } from '../search-params';

export const Route = createFileRoute('/revenue/customers/$source/$customer')({
  validateSearch: sourceSearchSchema,
  // The canonical customer link (D21, review N1; the CRM evidence links use it): the Customers
  // tab of that source with the customer's drawer open.
  beforeLoad: ({ params }) => {
    // eslint-disable-next-line @typescript-eslint/only-throw-error -- router control flow
    throw redirect({
      to: '/revenue',
      search: {
        tab: 'customers',
        source: params.source,
        peek: `stripe:${params.source}:${params.customer}`,
      },
      replace: true,
    } as never);
  },
});
