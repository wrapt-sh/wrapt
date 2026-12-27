/**
 * The view bar's tabs of every `/product` route (ADR-0026: tabs are path segments). A route with a
 * `staticData.title` shows its own `tabs` (the shell reads them there, as the Inbox's), so they
 * live here once. Workspaces comes after Retention (mockup `vProduct`), then Explore and Catalog.
 */
export const PRODUCT_TABS = [
  { id: 'metrics', label: 'Metrics', to: '/product' },
  { id: 'funnels', label: 'Funnels', to: '/product/funnels' },
  { id: 'retention', label: 'Retention', to: '/product/retention' },
  { id: 'workspaces', label: 'Workspaces', to: '/product/workspaces' },
  { id: 'explore', label: 'Explore', to: '/product/explore' },
  { id: 'catalog', label: 'Catalog', to: '/product/catalog' },
  { id: 'changes', label: 'Changes', to: '/product/changes' },
] as const;

/** The view bar of every product route: the title is the mockup's, the top-menu label stays "Product". */
export const PRODUCT_VIEW = {
  title: 'Product analytics',
  icon: 'product',
  tabs: PRODUCT_TABS,
  defaultTab: 'metrics',
} as const;
