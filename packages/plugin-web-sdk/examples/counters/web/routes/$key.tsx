import { pluginRoute } from '@wrapt/plugin-web-sdk';
import { lazy } from 'react';

const CountersScreen = lazy(() => import('../CountersScreen'));

export const Route = pluginRoute('/counters/$key')({
  staticData: { title: 'Counter', icon: 'counters' },
  component: CounterPage,
});

function CounterPage() {
  const { key } = Route.useParams();
  return <CountersScreen only={key} />;
}
