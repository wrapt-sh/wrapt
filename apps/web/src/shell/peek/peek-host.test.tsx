import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { DrawerTitle } from '@wrapt/ui';
import { lazy } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineModule, PeekActionsSlot, type ModuleManifest } from '@/shell/sdk';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { useAnnouncerStore } from '../frame/announcer';
import { mockBootstrap } from '../mocks/user';
import { initProjects, resetProjects, setCommittedSlug } from '../projects/store';
import type { RefResolver } from '../refs/types';

const dialog = () => screen.findByRole('dialog');

/** The fixture modules with a custom `Peek` on the Tasks ref spec. */
function modulesWithPeek(): readonly ModuleManifest[] {
  const Custom = lazy(() =>
    Promise.resolve({
      default: ({ refId }: { refId: string }) => <p>Custom task peek for {refId}</p>,
    }),
  );
  return createFixtureModules().map((m) =>
    m.id === 'tasks'
      ? defineModule({
          ...m,
          refs: (m.refs ?? []).map((spec) => ({ ...spec, Peek: Custom })),
        })
      : m,
  );
}

beforeEach(() => {
  useAnnouncerStore.getState().clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  resetProjects();
});

describe('PeekHost', () => {
  it('@SHL-FR-23 renders nothing without peek', async () => {
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('@SHL-FR-23 opens the drawer with the title focused for ?peek=T-205', async () => {
    await renderApp('/tasks?peek=T-205', { services: createFixtureServices({ role: 'admin' }) });
    const heading = await screen.findByRole('heading', {
      name: 'Quality Check: list failing tests in the PR comment',
    });
    await waitFor(() => {
      expect(heading).toHaveFocus();
    });
    expect(heading).toHaveAttribute('tabindex', '-1');
    const drawer = await dialog();
    expect(drawer).toHaveAccessibleName('Quality Check: list failing tests in the PR comment');
    // A single header row, with the dialog title first in the body.
    expect(within(drawer).queryByText('Task', { exact: true })).toBeNull();
    expect(within(drawer).getByText('T-205')).toBeVisible();
    expect(heading.closest('[data-slot="drawer-body"]')).not.toBeNull();
    expect(drawer.querySelector('[data-slot="drawer-header"] h2')).toBeNull();
  });

  it("@SHL-FR-23 a rail peek is the wide sheet, with the module's own menu in a header of icon buttons", async () => {
    const Rail = lazy(() =>
      Promise.resolve({
        default: ({ refId }: { refId: string }) => (
          <>
            <PeekActionsSlot>
              <button type="button">Task menu</button>
            </PeekActionsSlot>
            <p>Both columns of {refId}</p>
          </>
        ),
      }),
    );
    const modules = createFixtureModules().map((m) =>
      m.id === 'tasks'
        ? defineModule({
            ...m,
            refs: (m.refs ?? []).map((spec) => ({
              ...spec,
              Peek: Rail,
              peekLayout: 'rail' as const,
            })),
          })
        : m,
    );
    await renderApp('/tasks?peek=T-205', {
      services: createFixtureServices({ role: 'admin', modules }),
    });
    const drawer = await dialog();
    const content = await within(drawer).findByText('Both columns of T-205');
    expect(drawer).toHaveAttribute('data-layout', 'rail');
    // The module draws both columns: the shell's body adds no padding and does not scroll.
    expect(content.closest('[data-slot="drawer-body"]')).toBeNull();
    const header = drawer.querySelector<HTMLElement>('[data-slot="drawer-header"]');
    if (!header) throw new Error('no header');
    expect(
      [...header.querySelectorAll('a, button')].map(
        (control) => control.getAttribute('aria-label') ?? control.textContent,
      ),
    ).toEqual(['Open full page', 'Copy link', 'Task menu', 'Close']);
  });

  it('@SHL-FR-23 a peek of another kind keeps the default sheet and its text actions', async () => {
    await renderApp('/tasks?peek=T-205', {
      services: createFixtureServices({ role: 'admin', modules: modulesWithPeek() }),
    });
    const drawer = await dialog();
    await within(drawer).findByText('Custom task peek for T-205');
    expect(drawer).not.toHaveAttribute('data-layout');
    expect(within(drawer).getByRole('button', { name: 'Copy link' })).toHaveTextContent(
      'Copy link',
    );
  });

  it("@SHL-FR-23 an external ref a module contributes opens that module's peek, without the resolver", async () => {
    const Customer = lazy(() =>
      Promise.resolve({
        default: ({
          refId,
          titleProps,
        }: {
          refId: string;
          titleProps?: React.ComponentProps<typeof DrawerTitle>;
        }) => (
          <>
            <DrawerTitle {...titleProps}>Acme Robotics</DrawerTitle>
            <p>External peek for {refId}</p>
          </>
        ),
      }),
    );
    const modules = createFixtureModules().map((m) =>
      m.id === 'tasks'
        ? defineModule({
            ...m,
            externalRefs: [
              {
                namespace: 'stripe',
                kind: 'customer',
                Peek: Customer,
                canonicalPath: (ref: string) => {
                  const [, source, customer] = ref.split(':');
                  return `/revenue/customers/${source ?? ''}/${customer ?? ''}`;
                },
              },
            ],
          })
        : m,
    );
    const failResolve = vi.fn(() => new Error('the resolver must not be asked'));
    await renderApp('/tasks?peek=stripe:main:cus_DT7cAcme01', {
      services: createFixtureServices({ role: 'admin', modules, failResolve }),
    });
    const drawer = await dialog();
    expect(await within(drawer).findByRole('heading', { name: 'Acme Robotics' })).toBeVisible();
    expect(within(drawer).getByText('External peek for stripe:main:cus_DT7cAcme01')).toBeVisible();
    expect(failResolve).not.toHaveBeenCalled();
    expect(within(drawer).getByRole('button', { name: 'Copy link' })).toBeVisible();
    expect(within(drawer).getByRole('button', { name: 'Close' })).toBeVisible();
    // Copy link writes the module's canonical path, not /r/<ref> (which only routes key refs).
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    await user.click(within(drawer).getByRole('button', { name: 'Copy link' }));
    expect(writeText).toHaveBeenCalledWith(
      `${window.location.origin}/revenue/customers/main/cus_DT7cAcme01`,
    );
    // With projects on, the copied link names the project so the recipient lands in it.
    initProjects({ ...mockBootstrap, isolation: true });
    setCommittedSlug('halcyon');
    // The first copy left the button on "Copied" for a moment.
    await user.click(within(drawer).getByRole('button', { name: /^(Copy link|Copied)$/ }));
    expect(writeText).toHaveBeenLastCalledWith(
      `${window.location.origin}/halcyon/revenue/customers/main/cus_DT7cAcme01`,
    );
  });

  it('@SHL-FR-21 an external ref no module claims keeps the resolver path', async () => {
    await renderApp('/tasks?peek=stripe:main:cus_DT7cAcme01', {
      services: createFixtureServices({ role: 'admin' }),
    });
    const drawer = await dialog();
    expect((await within(drawer).findAllByText('Not found')).length).toBeGreaterThan(0);
  });

  it('@SHL-FR-23 records a peek:open performance mark when the title is focused', async () => {
    const mark = vi.spyOn(performance, 'mark');
    await renderApp('/tasks?peek=T-205', { services: createFixtureServices({ role: 'admin' }) });
    await waitFor(() => {
      expect(mark).toHaveBeenCalledWith('peek:open');
    });
  });

  it('@SHL-FR-21 a placeholder per kind shows the kind label and the resolver title', async () => {
    await renderApp('/tasks?peek=N-1', { services: createFixtureServices({ role: 'admin' }) });
    const drawer = await dialog();
    expect(
      await within(drawer).findByRole('heading', { name: 'Acme positioning v3' }),
    ).toBeVisible();
    expect(within(drawer).queryByText('Note', { exact: true })).toBeNull();
    expect(within(drawer).getByText('N-1')).toBeVisible();
    expect(within(drawer).getByText(/arrives with the Notes module/)).toBeVisible();
  });

  it('@SHL-FR-21 C-41 is "C-41 · no access" for a member, without a title', async () => {
    await renderApp('/tasks?peek=C-41', { services: createFixtureServices({ role: 'member' }) });
    const drawer = await dialog();
    expect(await within(drawer).findByRole('heading', { name: 'C-41 · no access' })).toBeVisible();
    expect(within(drawer).getByText('CRM · company')).toBeVisible();
    expect(within(drawer).getByRole('button', { name: 'Request access' })).toBeDisabled();
  });

  it('@SHL-FR-21 T-12 is "T-12 · deleted"', async () => {
    await renderApp('/tasks?peek=T-12', { services: createFixtureServices({ role: 'admin' }) });
    const drawer = await dialog();
    expect(
      (await within(drawer).findAllByRole('heading', { name: 'T-12 · deleted' })).length,
    ).toBeGreaterThan(0);
  });

  it('@SHL-FR-21 ZZ-1 (unknown prefix) is "Not found" and echoes nothing', async () => {
    await renderApp('/tasks?peek=ZZ-1', { services: createFixtureServices({ role: 'admin' }) });
    const drawer = await dialog();
    expect((await within(drawer).findAllByText('Not found')).length).toBeGreaterThan(0);
    expect(within(drawer).queryByText(/ZZ-1/)).toBeNull();
  });

  it('@SHL-FR-21 a guest sees "Not found" for C-41, identical to a nonexistent ref', async () => {
    await renderApp('/tasks?peek=C-41', { services: createFixtureServices({ role: 'guest' }) });
    const drawer = await dialog();
    expect((await within(drawer).findAllByText('Not found')).length).toBeGreaterThan(0);
    expect(within(drawer).queryByText(/no access/)).toBeNull();
  });

  it('@SHL-FR-23 a merged ref replaces peek with the canonical ref, no new history entry', async () => {
    const { router } = await renderApp('/tasks?peek=C-912', {
      services: createFixtureServices({ role: 'admin' }),
    });
    await waitFor(() => {
      expect((router.state.location.search as { peek?: string }).peek).toBe('C-7');
    });
    expect(router.history.length).toBe(1);
    const drawer = await dialog();
    expect(await within(drawer).findByText('C-7')).toBeVisible();
  });

  it('@SHL-FR-23 a merge cycle ends in "Not found" instead of looping', async () => {
    const { router } = await renderApp('/tasks?peek=C-90', {
      services: createFixtureServices({ role: 'admin' }),
    });
    const drawer = await dialog();
    expect((await within(drawer).findAllByText('Not found')).length).toBeGreaterThan(0);
    expect(router.history.length).toBe(1);
  });

  it('@SHL-FR-23 the fixture Peek for T renders links to other refs', async () => {
    await renderApp('/tasks?peek=T-205', { services: createFixtureServices({ role: 'admin' }) });
    const drawer = await dialog();
    expect(await within(drawer).findByRole('link', { name: 'Note N-1' })).toHaveAttribute(
      'href',
      '/r/N-1',
    );
  });

  it('@SHL-FR-23 uses the manifest Peek for the prefix when the entity is readable', async () => {
    const services = createFixtureServices({ role: 'admin', modules: modulesWithPeek() });
    await renderApp('/tasks?peek=T-205', { services });
    expect(await screen.findByText('Custom task peek for T-205')).toBeVisible();
  });

  it('@SHL-FR-21 a deleted entity never reaches the manifest Peek', async () => {
    const services = createFixtureServices({ role: 'admin', modules: modulesWithPeek() });
    await renderApp('/tasks?peek=T-12', { services });
    const drawer = await dialog();
    await within(drawer).findAllByText(/deleted/);
    expect(screen.queryByText(/Custom task peek/)).toBeNull();
  });

  it('@SHL-FR-23 Copy link writes the absolute /r/ URL, shows "Copied" and announces it', async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    await renderApp('/tasks?peek=T-205', { services: createFixtureServices({ role: 'admin' }) });
    await user.click(await screen.findByRole('button', { name: 'Copy link' }));
    expect(writeText).toHaveBeenCalledWith(`${window.location.origin}/r/T-205`);
    expect(await screen.findByRole('button', { name: 'Copied' })).toBeVisible();
    const region = screen
      .getAllByRole('status')
      .find((el) => el.getAttribute('aria-atomic') === 'true');
    expect(region).toHaveTextContent('Link copied');
  });

  it('@SHL-FR-23 "Open full page" links to the registered route and goes to the destination', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks?peek=T-205', {
      services: createFixtureServices({ role: 'admin' }),
    });
    const link = await screen.findByRole('link', { name: 'Open full page' });
    expect(link).toHaveAttribute('href', '/tasks/T-205');
    await user.click(link);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
  });

  it('@SHL-FR-23 a contact the CRM opens has a full page, one that only the panel opens has none', async () => {
    const inCrm = await renderApp('/tasks?peek=C-41', {
      services: createFixtureServices({ role: 'admin' }),
    });
    expect(await screen.findByRole('link', { name: 'Open full page' })).toHaveAttribute(
      'href',
      '/crm/companies/C-41',
    );
    await act(() => inCrm.router.navigate({ to: '/tasks', search: {} }));

    const base = createFixtureServices({ role: 'admin' });
    const refs: RefResolver = {
      resolve: async (ref, options) => ({
        ...(await base.refs.resolve(ref, options)),
        url: `/?peek=${ref}`,
      }),
    };
    document.body.replaceChildren();
    await renderApp('/tasks?peek=C-41', { services: { ...base, refs } });
    const drawer = await dialog();
    expect(await within(drawer).findByText('C-41')).toBeVisible();
    expect(within(drawer).queryByRole('link', { name: 'Open full page' })).toBeNull();
    expect(within(drawer).getByRole('button', { name: 'Copy link' })).toBeVisible();
  });

  it('@SHL-FR-23 "Open full page" keeps a fragment anchor as a fragment', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks?peek=M-41%23u-311', {
      services: createFixtureServices({ role: 'admin' }),
    });
    const link = await screen.findByRole('link', { name: 'Open full page' });
    expect(link).toHaveAttribute('href', '/meetings/M-41#u-311');
    await user.click(link);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/meetings/M-41');
    });
    expect(router.state.location.hash).toBe('u-311');
  });

  it('@SHL-FR-23 a peek of an aliased ref keeps its time anchor in Open full page and Copy link', async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const { router } = await renderApp('/tasks?peek=OLD-41%4012:34', {
      services: createFixtureServices({ role: 'admin' }),
    });
    await waitFor(() => {
      expect((router.state.location.search as { peek?: string }).peek).toBe('M-41@12:34');
    });
    const link = await screen.findByRole('link', { name: 'Open full page' });
    expect(link).toHaveAttribute('href', '/meetings/M-41?t=754');
    await user.click(await screen.findByRole('button', { name: 'Copy link' }));
    expect(writeText).toHaveBeenCalledWith(`${window.location.origin}/r/M-41@12:34`);
  });

  it('@SHL-FR-23 Close on a deep link removes peek without a new entry and focuses the h1', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks?peek=T-205', {
      services: createFixtureServices({ role: 'admin' }),
    });
    await user.click(await screen.findByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
    expect(router.history.length).toBe(1);
    await waitFor(() => {
      expect(screen.getByRole('heading', { level: 1 })).toHaveFocus();
    });
  });

  it('@SHL-FR-23 Esc closes the peek', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks?peek=T-205', {
      services: createFixtureServices({ role: 'admin' }),
    });
    await dialog();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
    expect(router.history.length).toBe(1);
  });

  it('@SHL-FR-23 a resolver error shows the error with Retry', async () => {
    const user = userEvent.setup();
    let failing = true;
    const services = createFixtureServices({
      role: 'admin',
      failResolve: () => (failing ? new Error('network down') : undefined),
    });
    await renderApp('/tasks?peek=T-205', { services });
    const drawer = await dialog();
    expect(await within(drawer).findByRole('alert')).toHaveTextContent(/could not load/i);
    failing = false;
    await user.click(within(drawer).getByRole('button', { name: 'Retry' }));
    expect(
      await within(drawer).findByRole('heading', {
        name: 'Quality Check: list failing tests in the PR comment',
      }),
    ).toBeVisible();
  });
});
