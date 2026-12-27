import { createFileRoute, notFound } from '@tanstack/react-router';
import { SettingsPage } from '../components/SettingsPage';
import { sourceSearchSchema } from '../search-params';
import { SETTINGS, type SettingsSection } from '../types';

export const Route = createFileRoute('/revenue/settings/$section')({
  validateSearch: sourceSearchSchema,
  staticData: { title: 'Revenue', icon: 'revenue' },
  beforeLoad: ({ params }) => {
    // eslint-disable-next-line @typescript-eslint/only-throw-error -- router control flow
    if (!(SETTINGS as readonly string[]).includes(params.section)) throw notFound();
  },
  component: SettingsRoute,
});

/** `/revenue/settings/{sources|methodology|overrides|mapping}`. */
function SettingsRoute() {
  const { section } = Route.useParams();
  return <SettingsPage section={section as SettingsSection} />;
}
