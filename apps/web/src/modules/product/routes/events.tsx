import { createFileRoute } from '@tanstack/react-router';
import { DefinitionRedirect } from '../components/DefinitionRedirect';
import { productSearchSchema } from '../search-params';
import { PRODUCT_VIEW } from '../tabs';

export const Route = createFileRoute('/product/events')({
  validateSearch: productSearchSchema,
  staticData: PRODUCT_VIEW,
  component: EventsRoute,
});

/** `/product/events?definition={id}`: the graph route of an event definition; opens the Catalog's drawer. */
function EventsRoute() {
  return <DefinitionRedirect definition={Route.useSearch().definition} />;
}
