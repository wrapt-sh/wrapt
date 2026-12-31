import { pluginRoute } from '@wrapt/plugin-web-sdk';
import { lazy } from 'react';

const CountersScreen = lazy(() => import('../CountersScreen'));

export const Route = pluginRoute('/counters/')({
  staticData: { title: 'Counters', icon: 'counters' },
  component: () => <CountersScreen />,
});
