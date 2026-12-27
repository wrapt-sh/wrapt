import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import type { RefComponentProps } from '../sdk';
import { EntityChip } from './EntityChip';
import { EntityLink } from './EntityLink';

function TaskCard({ refId }: RefComponentProps) {
  return <p>Hover card of {refId}</p>;
}

/** The fixture modules with a hover card on the task spec only. */
const withHoverCard = () =>
  createFixtureModules().map((module) =>
    module.id === 'tasks' && module.refs
      ? { ...module, refs: module.refs.map((spec) => ({ ...spec, HoverCard: TaskCard })) }
      : module,
  );

function Page() {
  return (
    <div>
      <EntityLink refId="T-205">Open T-205</EntityLink>
      <EntityChip refId="T-206" title="Chip task" />
      <EntityLink refId="N-3">Open N-3</EntityLink>
    </div>
  );
}

const render = () =>
  renderLinks(Page, {
    services: createFixtureServices({ role: 'admin', modules: withHoverCard() }),
  });

describe('HoverCardHost (SHL-FR-20)', () => {
  it('shows the spec hover card when the pointer rests on a link, and hides it on leave', async () => {
    const user = userEvent.setup();
    await render();
    const link = screen.getByRole('link', { name: 'Open T-205' });
    expect(screen.queryByText('Hover card of T-205')).toBeNull();
    await user.hover(link);
    expect(await screen.findByText('Hover card of T-205')).toBeVisible();
    await user.unhover(link);
    await waitFor(() => {
      expect(screen.queryByText('Hover card of T-205')).toBeNull();
    });
  });

  it('shows it for a chip too', async () => {
    const user = userEvent.setup();
    await render();
    const chip = screen.getByRole('link', { name: /T-206/ });
    await user.hover(chip);
    expect(await screen.findByText('Hover card of T-206')).toBeVisible();
  });

  it('is inert for a ref whose spec has no hover card', async () => {
    const user = userEvent.setup();
    await render();
    const link = screen.getByRole('link', { name: 'Open N-3' });
    await user.hover(link);
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(screen.queryByRole('tooltip')).toBeNull();
    expect(link).toHaveAttribute('href', '/r/N-3');
    expect(link).not.toHaveAttribute('aria-describedby');
  });

  it('keeps the click behaviour: a plain click still opens the peek', async () => {
    const user = userEvent.setup();
    const { router } = await render();
    await user.click(screen.getByRole('link', { name: 'Open T-205' }));
    await waitFor(() => {
      expect((router.state.location.search as { peek?: string }).peek).toBe('T-205');
    });
  });
});
