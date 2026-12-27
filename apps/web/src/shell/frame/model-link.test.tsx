import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { ModelLink } from './ModelLink';

const services = () => createFixtureServices({ role: 'admin' });

describe('ModelLink onClick', () => {
  it("runs the caller's handler and still navigates client-side", async () => {
    const onClick = vi.fn();
    const { router } = await renderLinks(
      () => (
        <ModelLink to="/inbox" current={false} onClick={onClick}>
          Inbox link
        </ModelLink>
      ),
      { services: services() },
    );
    await userEvent.click(screen.getByRole('link', { name: 'Inbox link' }));
    expect(onClick).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
  });

  it("does not navigate when the caller's handler prevents the default", async () => {
    const { router } = await renderLinks(
      () => (
        <ModelLink
          to="/inbox"
          current={false}
          onClick={(event) => {
            event.preventDefault();
          }}
        >
          Inbox link
        </ModelLink>
      ),
      { services: services() },
    );
    await userEvent.click(screen.getByRole('link', { name: 'Inbox link' }));
    expect(router.state.location.pathname).toBe('/');
  });
});

describe('ModelLink hover and focus handlers', () => {
  it("runs the caller's onMouseEnter and the router's preload handler", async () => {
    const onMouseEnter = vi.fn();
    const { router } = await renderLinks(
      () => (
        <ModelLink to="/inbox" current={false} onMouseEnter={onMouseEnter}>
          Inbox link
        </ModelLink>
      ),
      { services: services() },
    );
    router.options.defaultPreloadDelay = 0;
    const preload = vi.spyOn(router, 'preloadRoute').mockResolvedValue(undefined);
    await userEvent.hover(screen.getByRole('link', { name: 'Inbox link' }));
    expect(onMouseEnter).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(preload).toHaveBeenCalled();
    });
  });
});
