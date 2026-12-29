import { expect, type APIResponse, type BrowserContext, type Page } from '@playwright/test';

/**
 * The slug of the project every journey works in: the workspace's Default project. Isolation is on
 * (ADR-0112) and Maya, an admin, reaches every project, so a request that works in one project
 * names it (`project.required` otherwise); a journey's own member sees only this one.
 */
export const E2E_PROJECT = 'default';

/** `path` with `project=default` in its query, for a create or a project-local read. */
export function inProject(path: string): string {
  return `${path}${path.includes('?') ? '&' : '?'}project=${E2E_PROJECT}`;
}

/** The first repository of the allow-list `dev/e2e.sh` sets (`WRAPT__THREADS__REPOS`). */
/** A valid `owner/name`: the platform rejects a dot in the owner, as a domain-style owner has. */
export const E2E_REPO = 'acme-e2e/app';

/**
 * Binds `repo` to the workspace's Default project (the one project of a deployment with isolation
 * off, and the current project of every journey) as a `github_repo` resource, the way Admin >
 * Projects > Repos does (PJ5: one repo list per project; the Threads project writes are gone).
 * Safe to run again: a repo that is already bound is left alone. Returns the project's name.
 */
export async function bindRepoToDefaultProject(
  context: BrowserContext,
  repo: string = E2E_REPO,
  baseBranch = 'main',
): Promise<string> {
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await context.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  expect(boot.ok()).toBe(true);
  const bootstrap = (await boot.json()) as {
    csrf_token: string;
    projects: { slug: string; name: string }[];
  };
  const project = bootstrap.projects[0];
  if (!project) throw new Error('the bootstrap lists no project');
  const path = `/api/v1/projects/${project.slug}/resources`;
  const listed = await context.request.get(`${path}?kind=github_repo`, {
    headers: { Origin: base },
  });
  expect(listed.ok(), await listed.text()).toBe(true);
  const items = ((await listed.json()) as { items: { external_id: string }[] }).items;
  if (!items.some((item) => item.external_id === repo)) {
    const bound = await context.request.post(path, {
      headers: {
        Origin: base,
        'X-CSRF-Token': bootstrap.csrf_token,
        'Idempotency-Key': `e2e-bind-${project.slug}-${repo.replaceAll(/[^a-z0-9]/gi, '-')}`,
      },
      data: { kind: 'github_repo', external_id: repo, config: { base_branch: baseBranch } },
    });
    expect(bound.status(), await bound.text()).toBe(201);
  }
  return project.name;
}

/** Sends a write to the server as the page's person: `path` starts below `/api/v1`. */
export async function write(
  page: Page,
  path: string,
  key: string,
  data?: unknown,
): Promise<APIResponse> {
  const base = process.env.WRAPT_E2E_BASE_URL ?? 'http://localhost:15173';
  const boot = await page.request.get('/api/v1/bootstrap', { headers: { Origin: base } });
  const { csrf_token } = (await boot.json()) as { csrf_token: string };
  const written = await page.request.post(`/api/v1${path}`, {
    headers: { Origin: base, 'X-CSRF-Token': csrf_token, 'Idempotency-Key': `e2e-${key}` },
    ...(data === undefined ? {} : { data }),
  });
  expect(written.ok(), await written.text()).toBe(true);
  return written;
}

/** Makes a project nobody has worked in yet. Returns its slug. */
export async function newProject(page: Page, slug: string): Promise<string> {
  await write(page, '/projects', slug, { slug, name: slug });
  return slug;
}

/** Switches a module off in a project, as Admin > Projects does. */
export async function switchOff(page: Page, project: string, module: string): Promise<void> {
  await write(page, `/projects/${project}/modules/${module}:disable`, `${project}-${module}-off`);
}
