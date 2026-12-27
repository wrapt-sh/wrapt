import { focusManager } from '@tanstack/react-query';
import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { keepProgress, readProgress } from './entry/progress';
import { acknowledgeFolders, blankPlan, withUse, type SetupProgress } from './plan/plan';
import {
  instanceView,
  pluginView,
  providerView,
  renderSetup,
  signupPolicy,
  type FakeAnswer,
  type FakeRoutes,
} from './test-support';

const ENABLE = 'POST /api/v1/admin/local-runner:enable';
const title = (name: string | RegExp) => screen.findByRole('heading', { level: 1, name });
const press = (name: string | RegExp) => userEvent.click(screen.getByRole('button', { name }));

const progress = (over: Partial<SetupProgress>): SetupProgress => ({
  plan: withUse(blankPlan(), 'always'),
  screen: 'setup',
  phase: 'applying',
  projectName: null,
  pasted: [],
  ...over,
});

/** A pending Wrapt that recorded a use. */
const recorded = (preset: string, over: object = {}): FakeRoutes => ({
  'GET /api/v1/admin/instance': { data: instanceView({ preset, ...over }) },
});

const account = (provider: string, sharing: string, holder: string) => ({
  id: `0195f000-0000-7000-8000-${provider.padEnd(12, '0').slice(0, 12)}`,
  provider,
  sharing,
  holder_id: holder,
  status: 'ok',
  credential: { credential_type: 'claude_oauth_token', fingerprint: 'fake' },
  last_error: null,
});

afterEach(() => {
  window.sessionStorage.clear();
});

describe('/setup with a session: who sees it', () => {
  it.each(['member', 'guest'] as const)('is Not found for a %s', async (role) => {
    const { calls } = await renderSetup({ role });
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeVisible();
    expect(calls.filter((c) => c.key.includes('/admin/'))).toEqual([]);
  });

  it('is Not found once setup is complete', async () => {
    await renderSetup({ pending: false });
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeVisible();
  });

  it('is Not found once setup is complete, whatever this tab still has', async () => {
    keepProgress(progress({ phase: 'applied' }));
    await renderSetup({ pending: false });
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeVisible();
  });
});

describe('/setup with a session: an interrupted setup', () => {
  it('asks the use first on a Wrapt that recorded none', async () => {
    await renderSetup();
    expect(await title('How will you use Wrapt?')).toBeVisible();
  });

  it('a server with an older setup half done gets the questions, not the project', async () => {
    const { calls } = await renderSetup({
      routes: {
        ...recorded('company', { preset_applied: true }),
        'GET /api/v1/plugins': {
          data: {
            items: [
              pluginView('tasks', 'Tasks', { state: 'enabled' }),
              pluginView('crm', 'CRM', { state: 'enabled' }),
              pluginView('notes', 'Notes'),
            ],
          },
        },
        'GET /api/v1/admin/ai-payer': { data: { choice: 'pooled_seats', options: [] } },
        'GET /api/v1/admin/signup': {
          data: signupPolicy({ mode: 'domain', domains: ['wrapt.example'] }),
        },
        'GET /api/v1/admin/auth-providers': {
          data: {
            items: [
              providerView('password', { enabled: false }),
              providerView('google', { enabled: true }),
            ],
          },
        },
        'GET /api/v1/admin/invites': {
          data: {
            items: [{ email: 'lena.brandt@wrapt.example', state: 'pending' }],
            next_cursor: null,
          },
        },
      },
    });
    await title('What should Wrapt include?');
    expect(screen.getByRole('button', { name: /Tasks/ })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: /CRM/ })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: /Notes/ })).toHaveAttribute('aria-pressed', 'false');
    await press('Continue with 2 plugins');
    await title('Connect your AI accounts');
    expect(screen.getByRole('radio', { name: /Pooled seats/ })).toBeChecked();
    await press('Continue');
    await title('Sign-in and people');
    expect(screen.getByText('Company domain')).toBeVisible();
    expect(screen.getByText('Anyone with an address at wrapt.example')).toBeVisible();
    expect(screen.getByText('Google')).toBeVisible();
    expect(screen.getByText('Off')).toBeVisible();
    expect(screen.getByText('Already invited: lena.brandt@wrapt.example')).toBeVisible();
    await press('Continue');
    // The account exists, so nobody is asked for one.
    await title('Ready to set up');
    expect(calls.filter((c) => !c.key.startsWith('GET '))).toEqual([]);
  });

  it('shows the accounts that work already, and only those that are theirs', async () => {
    const { services } = await renderSetup({ pending: false });
    const mine = services.user.id;
    document.body.replaceChildren();
    await renderSetup({
      routes: {
        ...recorded('personal'),
        'GET /api/v1/threads/pool/buckets': {
          data: [
            account('anthropic', 'personal', mine),
            account('openai', 'personal', '0195f000-0000-7000-8000-0000000000ff'),
          ],
        },
      },
    });
    await title('What should Wrapt include?');
    await press(/^Continue/);
    await title('Connect your AI accounts');
    expect(screen.getByRole('group', { name: 'Claude Code' })).toHaveTextContent('Connected');
    expect(screen.getByRole('group', { name: 'Codex' })).toHaveTextContent('Not added');
  });

  it('turns folders on only after Continue beside the sentence about them', async () => {
    const { calls } = await renderSetup({ routes: recorded('local', { local_mode: true }) });
    await title('Where should agents work?');
    expect(screen.getByText(/they can read and change what your account can/)).toBeVisible();
    expect(calls.map((c) => c.key)).not.toContain(ENABLE);
    await press('Continue');
    await press(/^Continue/);
    await title('Connect your AI accounts');
    await press('Set up Wrapt');
    await title(/^Setting up Wrapt on this/);
    expect(screen.getByText('Turning on folders for agents')).toBeVisible();
  });

  it('a running list with folders nobody agreed to leaves them off', async () => {
    const plan = withUse(blankPlan(), 'solo');
    keepProgress(progress({ plan: { ...plan, agents: 'folders', foldersAcknowledged: false } }));
    const { calls } = await renderSetup({ routes: recorded('local') });
    await title(/^Setting up Wrapt on this/);
    expect(screen.queryByText('Turning on folders for agents')).toBeNull();
    expect(calls.map((c) => c.key)).not.toContain(ENABLE);
  });

  it('goes on with the list that was running, whatever the server says', async () => {
    keepProgress(progress({ plan: acknowledgeFolders(withUse(blankPlan(), 'solo')) }));
    await renderSetup({ routes: recorded('local', { preset_applied: true }) });
    expect(await title(/^Setting up Wrapt on this/)).toBeVisible();
  });

  it('leaves out answers for another use than the server recorded', async () => {
    keepProgress(progress({ plan: withUse(blankPlan(), 'team') }));
    await renderSetup({ routes: recorded('personal') });
    expect(await title('What should Wrapt include?')).toBeVisible();
  });

  describe('while the person is away on another page', () => {
    /** The window loses the focus and gets it back, as after a visit to a provider's key page. */
    const comeBack = async () => {
      await act(async () => {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
        await new Promise((resolve) => setTimeout(resolve, 20));
      });
    };
    /** A Wrapt that answers the first reads, and any later one slowly or not at all. */
    const once = (later: FakeAnswer): FakeRoutes => {
      let reads = 0;
      return {
        ...recorded('personal'),
        'GET /api/v1/admin/auth-providers': () => {
          reads += 1;
          return reads === 1 ? { data: { items: [providerView('password')] } } : later;
        },
      };
    };
    afterEach(() => {
      focusManager.setFocused(undefined);
    });

    it.each<[string, FakeAnswer]>([
      ['is slow', { pending: true }],
      ['does not answer', { status: 503 }],
    ])('keeps the answers and what was pasted, when the server then %s', async (_, later) => {
      await renderSetup({ routes: once(later) });
      await title('What should Wrapt include?');
      await userEvent.click(screen.getByRole('radio', { name: /Will decide later/ }));
      await press(/^Continue/);
      await title('Connect your AI accounts');
      await userEvent.click(screen.getByLabelText('Claude Code login'));
      await userEvent.paste('half a login');
      await comeBack();
      expect(screen.getByRole('heading', { name: 'Connect your AI accounts' })).toBeVisible();
      expect(screen.getByLabelText('Claude Code login')).toHaveValue('half a login');
    });

    it('keeps the running list', async () => {
      await renderSetup({ routes: once({ pending: true }) });
      await title('What should Wrapt include?');
      await press(/^Continue/);
      await title('Connect your AI accounts');
      await press('Skip for now');
      await title('Ready to set up');
      await press('Set up Wrapt');
      await title(/^(Setting up Wrapt|Wrapt is set up) on this server$/);
      const list = screen.getByRole('list');
      await comeBack();
      expect(screen.getByRole('list')).toBe(list);
    });
  });

  it('offers to try again when the server does not answer', async () => {
    let up = false;
    await renderSetup({
      routes: {
        'GET /api/v1/admin/instance': () => (up ? { data: instanceView() } : { status: 503 }),
      },
    });
    await title('Setup could not be loaded');
    up = true;
    await press('Try again');
    expect(await title('How will you use Wrapt?')).toBeVisible();
  });
});

describe('/setup with a session: the first project and Done', () => {
  it('goes to the project once the list is done, then to Done, then Home', async () => {
    keepProgress(progress({ phase: 'applied' }));
    const { router, services } = await renderSetup({ routes: recorded('personal') });
    await title('Your first project');
    await press('Continue');
    expect(await title('Wrapt is ready')).toBeVisible();
    expect(services.setup?.isPending()).toBe(false);
    expect(readProgress()?.phase).toBe('finished');
    await press('Open Wrapt');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/');
    });
    expect(readProgress()).toBeNull();
  });

  it('keeps Done over a reload', async () => {
    keepProgress(progress({ phase: 'finished', screen: 'done' }));
    await renderSetup({ pending: false });
    expect(await title('Wrapt is ready')).toBeVisible();
  });

  it('keeps a typed name over a reload', async () => {
    keepProgress(progress({ phase: 'applied' }));
    await renderSetup({ routes: recorded('personal') });
    await title('Your first project');
    await userEvent.clear(screen.getByLabelText('Name'));
    await userEvent.type(screen.getByLabelText('Name'), 'Northwind');
    expect(readProgress()).toMatchObject({ phase: 'applied', projectName: 'Northwind' });
  });
});
