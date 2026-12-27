import type { Decorator } from '@storybook/react-vite';
import {
  createMemoryHistory,
  createRootRouteWithContext,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { createContext, use, useState, type ReactNode } from 'react';
import { ShortcutProvider } from '@/shell/keyboard/ShortcutProvider';
import { ShellServicesContext, type ShellServices } from '@/shell/services';
import { createFixtureServices } from './fixtures/services';

const StoryContent = createContext<ReactNode>(null);

function StoryOutlet() {
  return <>{use(StoryContent)}</>;
}

/**
 * Wraps a story in a memory-history router and the shell services (fixture services by default),
 * so shell components that use `Link`, `useNavigate` or `useShellServices` render as in the app.
 * The story is the root route's component: every URL shows it.
 */
function ShellHost({
  services,
  url,
  children,
}: {
  services: ShellServices;
  url: string;
  children: ReactNode;
}) {
  const [router] = useState(() => {
    const root = createRootRouteWithContext<{ shell: ShellServices }>()({
      component: () => (
        <ShellServicesContext value={services}>
          <ShortcutProvider>
            <StoryOutlet />
          </ShortcutProvider>
        </ShellServicesContext>
      ),
    });
    const tree = root.addChildren([
      createRoute({ getParentRoute: () => root, path: '/' }),
      createRoute({ getParentRoute: () => root, path: '$' }),
    ]);
    return createRouter({
      routeTree: tree,
      context: { shell: services },
      history: createMemoryHistory({ initialEntries: [url] }),
    });
  });
  return (
    <StoryContent value={children}>
      <RouterProvider router={router} />
    </StoryContent>
  );
}

export interface WithShellOptions {
  services?: ShellServices;
  /** The URL the story's router starts at. */
  url?: string;
}

/** Storybook decorator: the story inside a router and the shell services context. */
export function withShell({ services, url = '/' }: WithShellOptions = {}): Decorator {
  const shared = services ?? createFixtureServices();
  return (Story) => (
    <ShellHost services={shared} url={url}>
      <Story />
    </ShellHost>
  );
}
