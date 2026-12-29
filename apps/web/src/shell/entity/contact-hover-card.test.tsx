import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { defineModule, type RefComponentProps } from '../sdk';
import { EntityLink } from './EntityLink';

const mocks = vi.hoisted(() => ({ crm: true }));
vi.mock('../directory/use-crm-on', () => ({ useCrmOn: () => mocks.crm }));

beforeEach(() => {
  mocks.crm = true;
});

function CompanyCard({ refId }: RefComponentProps) {
  return <p>Hover card of {refId}</p>;
}
const modules = () =>
  createFixtureModules().map((m) =>
    m.id === 'crm'
      ? defineModule({
          ...m,
          refs: (m.refs ?? []).map((spec) => ({ ...spec, HoverCard: CompanyCard })),
        })
      : m,
  );
const Page = () => <EntityLink refId="C-41">Kestrel Robotics</EntityLink>;
const show = () =>
  renderLinks(Page, { services: createFixtureServices({ role: 'admin', modules: modules() }) });

describe('the hover card of a contact', () => {
  it("is the CRM's while the CRM is on", async () => {
    await show();
    await userEvent.setup().hover(screen.getByRole('link', { name: 'Kestrel Robotics' }));
    expect(await screen.findByText('Hover card of C-41')).toBeVisible();
  });

  it('does not show while the CRM is off, but the link stays', async () => {
    mocks.crm = false;
    await show();
    const link = screen.getByRole('link', { name: 'Kestrel Robotics' });
    expect(link).toHaveAttribute('href', '/r/C-41');
    await userEvent.setup().hover(link);
    await new Promise((r) => setTimeout(r, 600));
    expect(screen.queryByText('Hover card of C-41')).toBeNull();
  });
});
