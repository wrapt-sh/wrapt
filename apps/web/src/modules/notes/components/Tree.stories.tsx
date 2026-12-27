import type { Decorator, Meta, StoryObj } from '@storybook/react-vite';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from '@tanstack/react-router';
import { useState, type ReactNode } from 'react';
import { expect, within } from 'storybook/test';
import { sharedQuery, spacesQuery, toTreeSnapshot, treeQuery } from '../requests';
import type { SharedNode, Space, SpaceKind, TreeNode } from '../types';
import { Tree } from './Tree';

/* The page tree over a seeded cache: no server, no data layer (fictional data). */

const space = (id: string, name: string, kind: SpaceKind, rank: string): Space => ({
  id,
  ref: `notes_space:${id}`,
  version: 1,
  name,
  icon: null,
  kind,
  owner_id: kind === 'private' ? 'u-maya' : null,
  rank,
  default_role: 'editor',
  default_agent_policy: 'direct',
  project: null,
  my_role: 'admin',
  created_at: '2026-10-01T10:00:00Z',
  updated_at: '2026-10-01T10:00:00Z',
  member_count: null,
  archived_at: null,
});

const node = (
  n: number,
  title: string,
  parent: number | null,
  rank: string,
  icon: string | null = null,
): TreeNode => ({
  id: `0198f0c0-2000-7000-8000-${String(n).padStart(12, '0')}`,
  key: `N-${String(n)}`,
  title,
  icon,
  parent: parent === null ? null : `N-${String(parent)}`,
  rank,
  child_count: 0,
  shared: false,
  role: 'editor',
});

/** A page Tom shared with her; the tree reads nothing about the space it is in. */
const given = (n: number, title: string, at: string, icon: string): SharedNode => ({
  ...{ id: `0198f0c0-2000-7000-8000-${String(n).padStart(12, '0')}`, key: `N-${String(n)}` },
  ...{ title, icon, parent: null, rank: 'a', child_count: 0 },
  ...{ space_id: 's-tom', role: 'commenter', mine: false },
  share: { by: 'u-tom', at, people: 1 },
});

const SPACES = [
  space('s-product', 'Product', 'workspace', 'a'),
  space('s-leadership', 'Leadership', 'restricted', 'b'),
  space('s-private', 'Private', 'private', 'z'),
];

const PRODUCT = [
  node(1, 'Product handbook', null, 'a', '📘'),
  node(2, 'Roadmap', 1, 'a', '🗺️'),
  node(3, 'Q4 plan', 2, 'a'),
  node(4, 'Pricing page copy', 2, 'b', '💰'),
  node(5, 'Release process', 1, 'b'),
  node(6, 'Weekly sync notes', null, 'b'),
];

const SHARED = [
  given(18, 'Runner cost estimates', '2026-10-18T09:00:00Z', '🧮'),
  given(21, 'Demo script for pilots', '2026-10-12T09:00:00Z', '🎬'),
];

function seeded(): QueryClient {
  const client = new QueryClient({
    defaultOptions: { queries: { staleTime: Infinity, retry: false } },
  });
  client.setQueryData(spacesQuery().queryKey, { items: SPACES });
  client.setQueryData(treeQuery('s-product').queryKey, toTreeSnapshot(PRODUCT));
  client.setQueryData(
    treeQuery('s-leadership').queryKey,
    toTreeSnapshot([node(12, 'Hiring plan 2027', null, 'a', '🧑‍💼')]),
  );
  client.setQueryData(treeQuery('s-private').queryKey, toTreeSnapshot([]));
  client.setQueryData(sharedQuery().queryKey, { items: SHARED.map((page) => ({ node: page })) });
  return client;
}

function StoryApp({ children }: { children: ReactNode }) {
  const [client] = useState(seeded);
  const [router] = useState(() => {
    const root = createRootRoute({ component: Outlet });
    const tree = root.addChildren([
      createRoute({ getParentRoute: () => root, path: '/' }),
      createRoute({ getParentRoute: () => root, path: '$' }),
    ]);
    return createRouter({
      routeTree: tree,
      history: createMemoryHistory({ initialEntries: ['/'] }),
      defaultComponent: () => <>{children}</>,
    });
  });
  return (
    <QueryClientProvider client={client}>
      <div className="w-[250px] bg-sunken p-2.5">
        <RouterProvider router={router} />
      </div>
    </QueryClientProvider>
  );
}

/** A query client with the cache above and a router, so the tree's links and hooks work. */
const withApp: Decorator = (Story) => (
  <StoryApp>
    <Story />
  </StoryApp>
);

const meta = {
  title: 'Notes/Tree',
  component: Tree,
  decorators: [withApp],
  parameters: { layout: 'padded' },
} satisfies Meta<typeof Tree>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Three levels with the open page's ancestors expanded: Product, Product handbook, Roadmap, Q4 plan. */
export const ThreeLevels: Story = {
  args: { currentKey: 'N-3' },
  play: async ({ canvasElement }) => {
    const tree = await within(canvasElement).findByRole('tree', { name: 'Pages' });
    const current = await within(tree).findByRole('treeitem', { name: 'Q4 plan' });
    await expect(current).toHaveAttribute('aria-current', 'page');
    await expect(current).toHaveAttribute('aria-level', '5');
    await expect(within(tree).getByRole('treeitem', { name: 'Roadmap' })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    await expect(within(tree).getByText('No pages')).toBeVisible();
  },
};

/** Nothing open: spaces open, pages collapsed. */
export const Collapsed: Story = {
  args: { currentKey: undefined },
};
