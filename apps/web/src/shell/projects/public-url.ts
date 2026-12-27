import { createProjectsRewrite } from './rewrite';
import { getProjectsState, type ProjectsState } from './store';

const BASE = 'http://public.invalid';

/**
 * The public form of an internal path (`/revenue/customers/x` gives `/halcyon/revenue/customers/x`)
 * for a link that is copied or shared. It is the router's own `rewrite.output`, so it adds the
 * committed project exactly where the router does and is the identity while projects are off.
 */
export function toPublicPath(
  path: string,
  moduleBasePaths: readonly string[],
  getState: () => ProjectsState = getProjectsState,
): string {
  const { output } = createProjectsRewrite({ moduleBasePaths, getState });
  const url = output({ url: new URL(path, BASE) });
  return `${url.pathname}${url.search}${url.hash}`;
}
