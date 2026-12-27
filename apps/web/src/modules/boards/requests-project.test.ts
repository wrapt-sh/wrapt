import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { createBoard, createFolder } from './requests';

/*
 * PJ5: boards records are made in the current project (`project` is the slug, in the body of the
 * create). Without a project in the shell nothing is added, so an older server keeps working. The
 * project is the SDK's `currentProjectSlug`; a module test may not reach the shell's store.
 */

const project = vi.hoisted(() => ({ slug: undefined as string | undefined }));
vi.mock('@/shell/sdk', async (importActual) => ({
  ...(await importActual<typeof import('@/shell/sdk')>()),
  currentProjectSlug: () => project.slug,
}));

const bodies: { path: string; body: Record<string, unknown> }[] = [];
const server = setupServer(
  ...['/api/v1/boards', '/api/v1/board-folders'].map((path) =>
    http.post(path, async ({ request }) => {
      bodies.push({ path, body: (await request.json()) as Record<string, unknown> });
      return HttpResponse.json(
        { key: 'X-1', id: 'f-1', name: 'n', loop: { key: 'L-9' } },
        { status: 201 },
      );
    }),
  ),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  bodies.length = 0;
  project.slug = undefined;
});
afterEach(() => {
  server.resetHandlers();
});

describe('creates in the current project', () => {
  it('puts the slug in the body of a create', async () => {
    project.slug = 'halcyon';
    await createBoard({ title: 'Retro' }, 'k1');
    await createFolder('Plans', 'k2');
    expect(bodies.map((b) => [b.path, b.body['project']])).toEqual([
      ['/api/v1/boards', 'halcyon'],
      ['/api/v1/board-folders', 'halcyon'],
    ]);
  });

  it('adds nothing while the shell knows no project', async () => {
    await createBoard({ title: 'Retro' }, 'k1');
    await createFolder('Plans', 'k2');
    expect(bodies.map((b) => 'project' in b.body)).toEqual([false, false]);
  });
});
