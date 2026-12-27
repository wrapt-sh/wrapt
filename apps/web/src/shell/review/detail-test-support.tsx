import { QueryClientProvider } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRouteWithContext,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { render, type RenderResult } from '@testing-library/react';
import { createContext, use, type ReactNode } from 'react';
import { afterEach, beforeEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer, type DataLayer } from '@/data/layer';
import { takeNotifications } from '@/data/notify';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { resetMockInbox } from '@/mocks/inbox';
import { mockReview, resetMockReview } from '@/mocks/review';
import { resetMockTasks } from '@/mocks/tasks';
import { startMockSession } from '@/mocks/state';
import { ShortcutProvider } from '@/shell/keyboard/ShortcutProvider';
import { ShellServicesContext, type ShellServices } from '@/shell/services';
import { newQueryClient } from '@/test/data-layer';
import { createFixtureServices } from '@/test/fixtures/services';
import { required, setupInboxTests } from '@/test/inbox-app';
import { ProposalDetail } from './ProposalDetail';

const Content = createContext<ReactNode>(null);
const Outlet = () => <>{use(Content)}</>;
let layers: DataLayer[] = [];

export function setupReviewTests() {
  setupInboxTests();
  beforeEach(() => {
    resetMockTasks();
    resetMockInbox();
    resetMockReview();
    takeNotifications();
  });
  afterEach(() => {
    for (const layer of layers) {
      layer.dispose();
      layer.queryClient.clear();
    }
    layers = [];
    setDataLayer(undefined);
    takeNotifications();
  });
}

interface ReviewView extends RenderResult {
  layer: DataLayer;
  queryClient: ReturnType<typeof newQueryClient>;
  rerenderContent: (node: ReactNode) => void;
}
export async function renderReview(content: ReactNode, viewer = 0): Promise<ReviewView> {
  const person = required(MOCK_USERS[viewer]);
  const session = startMockSession(person.user.id);
  sessionStore.getState().setSession({
    csrfToken: session.csrfToken,
    userId: person.user.id,
    role: person.role,
  });
  const base = createFixtureServices({ api: createAppApi({ release: 'test' }) });
  const services: ShellServices = {
    ...base,
    user: {
      ...base.user,
      id: person.user.id,
      name: person.user.display_name,
      role: person.role,
    },
  };
  const queryClient = newQueryClient();
  const layer = createDataLayer(queryClient, {
    registry: services.registry,
    viewer: () => ({ role: services.user.role, features: [] }),
  });
  layers.push(layer);
  setDataLayer(layer);
  const root = createRootRouteWithContext<{ shell: ShellServices }>()({
    component: () => (
      <ShellServicesContext value={services}>
        <ShortcutProvider>
          <Outlet />
        </ShortcutProvider>
      </ShellServicesContext>
    ),
  });
  const router = createRouter({
    routeTree: root,
    context: { shell: services },
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  await router.load();
  const tree = (node: ReactNode) => (
    <QueryClientProvider client={queryClient}>
      <Content value={node}>
        <RouterProvider router={router} />
      </Content>
    </QueryClientProvider>
  );
  const view = render(tree(content));
  return {
    ...view,
    layer,
    queryClient,
    rerenderContent: (node: ReactNode) => {
      view.rerender(tree(node));
    },
  };
}

export const proposal = (key = 'PC-1') => required(mockReview.items.get(key));
export const posts = () => mockReview.requests.filter((r) => r.method === 'POST');
export const detailNode = (key = 'PC-1') => (
  <ProposalDetail proposalKey={key} onClose={() => undefined} />
);
export const renderDetail = (key = 'PC-1', viewer = 0): Promise<ReviewView> =>
  renderReview(detailNode(key), viewer);
