import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { runAxe } from '@/test/axe';
import { keepProgress } from '../entry/progress';
import { blankPlan, withUse } from '../plan/plan';
import {
  demoStatus,
  instanceView,
  projectList,
  projectView,
  renderSetup,
  serverSteps,
  type FakeCall,
  type FakeRoutes,
} from '../test-support';

const SAVE = 'PATCH /api/v1/projects/{slug}';
const COMPLETE = 'POST /api/v1/admin/instance/setup:complete';
const APPLY = 'POST /api/v1/admin/demo:apply';
const BIND = 'POST /api/v1/projects/{slug}/resources';
const UNBIND = 'DELETE /api/v1/projects/{slug}/resources/{id}';
const title = (name: string) => screen.findByRole('heading', { level: 1, name });
const press = (name: string | RegExp) => userEvent.click(screen.getByRole('button', { name }));
const writes = (calls: FakeCall[]) => calls.map((c) => c.key).filter((k) => !k.startsWith('GET '));

/** The project screen of a Wrapt with this preset, after its list is done. */
async function show(routes: FakeRoutes = {}, preset = 'personal') {
  keepProgress({
    plan: withUse(blankPlan(), 'always'),
    screen: 'project',
    phase: 'applied',
    projectName: null,
    pasted: [],
  });
  const view = await renderSetup({
    routes: { 'GET /api/v1/admin/instance': { data: instanceView({ preset }) }, ...routes },
  });
  await title('Your first project');
  return view;
}
async function name(text: string) {
  await userEvent.clear(screen.getByLabelText('Name'));
  if (text !== '') await userEvent.type(screen.getByLabelText('Name'), text);
}

afterEach(() => {
  window.sessionStorage.clear();
});

describe('the first project', () => {
  it('has no way on without a name', async () => {
    const { calls } = await show();
    expect(screen.getByLabelText('Name')).toHaveValue('Main');
    await name('   ');
    expect(screen.getByRole('button', { name: 'Continue' })).toBeDisabled();
    expect(screen.queryByRole('button', { name: /skip/i })).toBeNull();
    await userEvent.type(screen.getByLabelText('Name'), '{Enter}');
    expect(writes(calls)).toEqual([]);
  });

  it('saves the name, then ends setup', async () => {
    const { calls } = await show();
    await name('Northwind');
    await press('Continue');
    await title('Wrapt is ready');
    expect(writes(calls)).toEqual([SAVE, COMPLETE]);
    expect(calls.find((c) => c.key === SAVE)).toMatchObject({
      body: { name: 'Northwind' },
      pathParams: { slug: 'main' },
    });
  });

  it('writes no name that did not change', async () => {
    const { calls } = await show();
    await press('Continue');
    await title('Wrapt is ready');
    expect(writes(calls)).toEqual([COMPLETE]);
  });

  it('stays, with setup open, when the name cannot be saved', async () => {
    const { calls, services } = await show({ [SAVE]: { status: 500 } });
    await name('Northwind');
    await press('Continue');
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.getByLabelText('Name')).toHaveValue('Northwind');
    expect(writes(calls)).toEqual([SAVE]);
    expect(services.setup?.isPending()).toBe(true);
  });

  it('stays when setup cannot be ended, and repeats nothing on the next try', async () => {
    let saved = projectView();
    let tries = 0;
    const { calls } = await show({
      'GET /api/v1/projects': () => ({ data: projectList(saved) }),
      [SAVE]: () => {
        saved = projectView({ name: 'Northwind', version: 3 });
        return { data: saved };
      },
      [COMPLETE]: () => {
        tries += 1;
        return tries === 1 ? { status: 500 } : { data: instanceView({ setup_state: 'complete' }) };
      },
    });
    await name('Northwind');
    await press('Continue');
    expect(await screen.findByRole('alert')).toBeVisible();
    await press('Continue');
    await title('Wrapt is ready');
    expect(writes(calls)).toEqual([SAVE, COMPLETE, COMPLETE]);
  });

  it('ticks off steps of a newer server that this page does not know', async () => {
    let left = ['instance', 'sign_in'];
    const { calls } = await show({
      'GET /api/v1/admin/instance/steps': { data: { items: serverSteps() } },
      'POST /api/v1/admin/instance/steps/{id}:complete': (call) => {
        left = left.filter((id) => id !== call.pathParams?.['id']);
        return { data: {} };
      },
      [COMPLETE]: () =>
        left.length > 0
          ? { status: 409, code: 'onboarding_incomplete', extension: { missing: left } }
          : { data: instanceView({ setup_state: 'complete' }) },
    });
    await press('Continue');
    const row = async (text: string) => {
      const found = (await screen.findByText(text)).closest<HTMLElement>('.ob3-lrow');
      if (found === null) throw new Error(`no row for ${text}`);
      return within(found).getByRole('button', { name: 'Mark as done' });
    };
    await userEvent.click(await row('Instance'));
    await userEvent.click(await row('Sign-in methods'));
    expect(await title('Wrapt is ready')).toBeVisible();
    expect(calls.filter((c) => c.key === COMPLETE)).toHaveLength(2);
  });
});

describe('the first project: sample data', () => {
  it('is never offered on this computer', async () => {
    const { calls } = await show({}, 'local');
    expect(screen.queryByText(/sample/i)).toBeNull();
    await press('Continue');
    await title('Wrapt is ready');
    expect(calls.map((c) => c.key)).not.toContain('GET /api/v1/admin/demo');
  });

  it('is off until it is chosen, and added before setup ends', async () => {
    const { calls } = await show();
    const add = screen.getByRole('button', { name: 'Add sample tasks and notes' });
    await waitFor(() => {
      expect(add).toBeEnabled();
    });
    expect(add).toHaveAttribute('aria-pressed', 'false');
    await userEvent.click(add);
    expect(writes(calls)).toEqual([]);
    await press('Continue');
    await title('Wrapt is ready');
    expect(writes(calls)).toEqual([APPLY, COMPLETE]);
  });

  it('says which part failed, and setup stays open', async () => {
    const { calls } = await show({
      [APPLY]: {
        data: { modules: [{ ...demoStatus().modules[0], error: 'The store is full.' }] },
      },
    });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /sample tasks/ })).toBeEnabled();
    });
    await press(/sample tasks/);
    await press('Continue');
    expect(await screen.findByRole('alert')).toHaveTextContent('Tasks: The store is full.');
    expect(writes(calls)).toEqual([APPLY]);
  });
});

describe('the first project: repositories', () => {
  const candidate = (repo: string) => ({
    repo,
    connection_id: null,
    default_branch: 'trunk',
    private: false,
    bound: false,
  });

  it('adds and removes one at a press, with its own main branch', async () => {
    let bound: object[] = [];
    const { calls, container } = await show({
      'GET /api/v1/threads/repos/available': {
        data: {
          source: 'github',
          items: [candidate('acme/web'), candidate('acme/api')],
          next_cursor: null,
        },
      },
      'GET /api/v1/projects/{slug}/resources': () => ({ data: { items: bound } }),
      [BIND]: (call) => {
        bound = [{ id: 'r1', kind: 'github_repo', ...(call.body as object) }];
        return { data: bound[0] };
      },
      [UNBIND]: () => {
        bound = [];
        return { data: undefined };
      },
    });
    const web = await screen.findByRole('button', { name: /acme\/web/ });
    expect(await runAxe(container)).toEqual([]);
    await userEvent.click(web);
    expect(await screen.findByRole('button', { name: 'Continue with 1 repository' })).toBeVisible();
    expect(calls.find((c) => c.key === BIND)?.body).toEqual({
      kind: 'github_repo',
      external_id: 'acme/web',
      config: { base_branch: 'trunk' },
    });
    await userEvent.click(web);
    expect(await screen.findByRole('button', { name: 'Continue' })).toBeVisible();
  });

  it('says where to add them when the server has no GitHub', async () => {
    await show();
    expect(
      await screen.findByText("Add repositories later, in the project's settings."),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Connect GitHub' })).toBeNull();
  });
});
