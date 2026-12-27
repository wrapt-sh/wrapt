import { createFileRoute } from '@tanstack/react-router';
import { WebScreen } from '../components/WebScreen';
import { webSearchSchema } from '../search-params';

export const Route = createFileRoute('/web/')({
  validateSearch: webSearchSchema,
  // The mockup's view title; the top-menu label stays "Web".
  staticData: { title: 'Web analytics', icon: 'web' },
  component: WebRoute,
});

/** `/web`: Overview, Companies and Events of a website property. */
function WebRoute() {
  return <WebScreen search={Route.useSearch()} />;
}
