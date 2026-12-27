import { useQueries, useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { useEffect } from 'react';
import { eventDefinitionQuery, registryEventsQuery } from '../api';
import { ProductFrame } from './ProductFrame';

/**
 * `/product/events?definition=<id>`, the route the graph gives an event definition (ADR-0008):
 * the registry reads a definition by namespace and name, so the registered events are read until
 * the one with this id is found, and the Catalog opens its drawer (`?event=`).
 */
export function DefinitionRedirect({ definition }: { definition: string | undefined }) {
  const router = useRouter();
  const list = useQuery(registryEventsQuery());
  const registered = (list.data ?? []).filter((e) => e.registered);
  const defs = useQueries({
    queries: registered.map((e) => eventDefinitionQuery(e.namespace, e.event)),
  });
  const found = defs.find((d) => d.data?.id === definition)?.data;
  const settled = list.isSuccess && defs.every((d) => !d.isPending);

  useEffect(() => {
    if (!found) return;
    void router.navigate({
      to: '/product/catalog',
      search: { event: `${found.namespace}/${found.name}` },
      replace: true,
    });
  }, [found, router]);

  return (
    <ProductFrame>
      {list.isError ? (
        <p role="alert" className="text-bad-ink">
          The event could not be loaded.
        </p>
      ) : !definition || (settled && !found) ? (
        <p className="text-fg-3">This event definition does not exist or you cannot see it.</p>
      ) : (
        <p role="status" className="text-fg-3">
          Loading
        </p>
      )}
    </ProductFrame>
  );
}
