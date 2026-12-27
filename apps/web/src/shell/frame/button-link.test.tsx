import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Button } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { runAxe } from '@/test/axe';
import { ButtonLink } from './ButtonLink';

async function renderLink(props: { disabled?: boolean; onClick?: () => void }) {
  const root = createRootRoute({
    component: () => (
      <>
        <button type="button">before</button>
        <ButtonLink to="/settings" {...props}>
          Open settings
        </ButtonLink>
        <button type="button">after</button>
      </>
    ),
  });
  const router = createRouter({
    routeTree: root.addChildren([
      createRoute({ getParentRoute: () => root, path: '/' }),
      createRoute({ getParentRoute: () => root, path: '/settings' }),
    ]),
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  const view = render(<RouterProvider router={router} />);
  await screen.findByRole('link', { name: 'Open settings' });
  return { router, container: view.container };
}

describe('ButtonLink', () => {
  it('enabled: is a link with an href and navigates on click', async () => {
    const onClick = vi.fn();
    const { router } = await renderLink({ onClick });
    const link = screen.getByRole('link', { name: 'Open settings' });
    expect(link).toHaveAttribute('href', '/settings');
    expect(link.className).toContain('border-line-2');
    await userEvent.click(link);
    expect(onClick).toHaveBeenCalledTimes(1);
    expect(router.state.location.pathname).toBe('/settings');
  });

  it('enabled: Enter on the focused link navigates', async () => {
    const user = userEvent.setup();
    const { router } = await renderLink({});
    await user.tab();
    await user.tab();
    expect(screen.getByRole('link', { name: 'Open settings' })).toHaveFocus();
    await user.keyboard('{Enter}');
    expect(router.state.location.pathname).toBe('/settings');
  });

  it('disabled: has no href, is announced as disabled, and stays out of the tab order', async () => {
    const user = userEvent.setup();
    await renderLink({ disabled: true });
    const link = screen.getByRole('link', { name: 'Open settings' });
    expect(link).not.toHaveAttribute('href');
    expect(link).toHaveAttribute('aria-disabled', 'true');
    expect(link).toHaveAttribute('tabindex', '-1');
    await user.tab();
    expect(screen.getByRole('button', { name: 'before' })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole('button', { name: 'after' })).toHaveFocus();
  });

  it('disabled: click and keys run no handler and do not navigate', async () => {
    const user = userEvent.setup();
    const onClick = vi.fn();
    const { router } = await renderLink({ disabled: true, onClick });
    const link = screen.getByRole('link', { name: 'Open settings' });
    await user.click(link);
    link.focus();
    await user.keyboard('{Enter}');
    await user.keyboard(' ');
    expect(onClick).not.toHaveBeenCalled();
    expect(router.state.location.pathname).toBe('/');
  });

  it('disabled: middle-click and the context menu have no destination to open', async () => {
    const { router } = await renderLink({ disabled: true });
    const link = screen.getByRole('link', { name: 'Open settings' });
    expect(link).not.toHaveAttribute('href');
    fireEvent(link, new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 }));
    fireEvent.mouseDown(link, { button: 1 });
    fireEvent.mouseUp(link, { button: 1 });
    expect(router.state.location.pathname).toBe('/');
    expect(link).not.toHaveAttribute('href');
  });

  it('has no axe violations, enabled or disabled', async () => {
    const enabled = await renderLink({});
    expect(await runAxe(enabled.container)).toEqual([]);
  });

  it('disabled has no axe violations', async () => {
    const disabled = await renderLink({ disabled: true });
    expect(await runAxe(disabled.container)).toEqual([]);
  });
});

/** The Button on its own, with a router Link as the render element (no ButtonLink to pass `disabled` on). */
describe('disabled Button rendered as a router Link', () => {
  async function renderBare(disabled: boolean, form: 'element' | 'function' = 'element') {
    const root = createRootRoute({
      component: () => (
        <Button
          nativeButton={false}
          render={
            form === 'element' ? (
              <Link to="/settings" />
            ) : (
              (props) => <Link to="/settings" {...props} />
            )
          }
          disabled={disabled}
        >
          Open settings
        </Button>
      ),
    });
    const router = createRouter({
      routeTree: root.addChildren([
        createRoute({ getParentRoute: () => root, path: '/' }),
        createRoute({ getParentRoute: () => root, path: '/settings' }),
      ]),
      history: createMemoryHistory({ initialEntries: ['/'] }),
    });
    render(<RouterProvider router={router} />);
    return { router, link: await screen.findByRole('link', { name: 'Open settings' }) };
  }

  it('enabled keeps the href', async () => {
    const { link } = await renderBare(false);
    expect(link).toHaveAttribute('href', '/settings');
  });

  it('disabled drops the href (the Link would regenerate it from `to`) and middle-click goes nowhere', async () => {
    const { router, link } = await renderBare(true);
    expect(link).not.toHaveAttribute('href');
    expect(link).toHaveAttribute('aria-disabled', 'true');
    fireEvent(link, new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 }));
    await userEvent.click(link);
    expect(router.state.location.pathname).toBe('/');
  });

  it('function-form render: enabled keeps the href', async () => {
    const { link } = await renderBare(false, 'function');
    expect(link).toHaveAttribute('href', '/settings');
  });

  it('function-form render: disabled drops the href and click and middle-click go nowhere', async () => {
    const { router, link } = await renderBare(true, 'function');
    expect(link).not.toHaveAttribute('href');
    expect(link).toHaveAttribute('aria-disabled', 'true');
    fireEvent(link, new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 }));
    await userEvent.click(link);
    expect(router.state.location.pathname).toBe('/');
  });
});
