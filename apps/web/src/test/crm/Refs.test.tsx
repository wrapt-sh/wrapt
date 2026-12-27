import { QueryClientProvider } from '@tanstack/react-query';
import { RouterContextProvider } from '@tanstack/react-router';
import { render, screen, waitFor, within } from '@testing-library/react';
import { Suspense, type ComponentType, type ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { modules } from '@/modules';
import { EntityChip, type SearchItem } from '@/shell/sdk';
import { runAxe } from '../axe';
import { open, queryClient, setupCrmWorld } from './harness';

setupCrmWorld();

const crm = modules.find((m) => m.id === 'crm');
const CrmSearchRow = crm?.search['company'] as ComponentType<{ item: SearchItem }>;
const spec = (prefix: string) => {
  const found = crm?.refs.find((r) => r.prefix === prefix);
  if (!found) throw new Error(`no ref spec ${prefix}`);
  return found;
};

/** A slot of the manifest rendered the way the shell would: inside the router and the query client. */
async function renderSlot(node: ReactNode, user = 0) {
  const { router } = await open('/crm', { user });
  await screen.findByRole('region', { name: 'Inbound' });
  return render(
    <QueryClientProvider client={queryClient}>
      <RouterContextProvider router={router}>
        <Suspense fallback="Loading slot…">{node}</Suspense>
      </RouterContextProvider>
    </QueryClientProvider>,
  );
}

describe('CRM chips (P5)', () => {
  it('shows the company and the deal by name with the stage glyph', async () => {
    const C = spec('C').ChipIcon;
    const D = spec('D').ChipIcon;
    const view = await renderSlot(
      <>
        <EntityChip refId="C-6" title="Halcyon Pay" icon={<C status="demo" />} />
        <EntityChip refId="D-6" title="Halcyon Pay" icon={<D status="pilot" />} />
      </>,
    );
    const [company, deal] = within(view.container).getAllByRole('link');
    expect(company).toHaveAttribute('href', '/r/C-6');
    expect(company).toHaveTextContent('Halcyon Pay');
    expect(within(company as HTMLElement).getByRole('img', { name: 'Demo' })).toBeVisible();
    expect(within(deal as HTMLElement).getByRole('img', { name: 'Pilot' })).toBeVisible();
  });

  it('falls back to the Inbound glyph for an unknown stage', async () => {
    const C = spec('C').ChipIcon;
    const view = await renderSlot(<C status={null} />);
    expect(within(view.container).getByRole('img', { name: 'Inbound' })).toBeVisible();
  });
});

describe('CRM hover cards (P5)', () => {
  it('the company card shows stage, owner, seats and value, next action', async () => {
    const HoverCard = spec('C').HoverCard;
    const view = await renderSlot(<HoverCard refId="C-6" />);
    const card = within(
      await within(view.container).findByRole('article', { name: 'Company Halcyon Pay' }),
    );
    expect(card.getByText('Stage').nextSibling).toHaveTextContent('Demo');
    expect(await card.findByText('Tom Becker')).toBeVisible();
    expect(card.getByText('Seats').nextSibling).toHaveTextContent('85 seats · $6,800/mo');
    expect(card.getByText('Next action').nextSibling).toHaveTextContent(/Follow-up ·/);
    expect(await runAxe(view.container)).toEqual([]);
  });

  it('the person card shows title, company and the email as the API gives it, masked without the class', async () => {
    const HoverCard = spec('P').HoverCard;
    const view = await renderSlot(<HoverCard refId="P-1" />, 1);
    const card = within(
      await within(view.container).findByRole('article', { name: 'Person Jonas Weber' }),
    );
    expect(card.getByText('Head of Engineering')).toBeVisible();
    expect(card.getByText('Kestrel Robotics')).toBeVisible();
    expect(card.getByText('Email').nextSibling).toHaveTextContent('j•••@kestrel-robotics.example');
    expect(await runAxe(view.container)).toEqual([]);
  });

  it('shows the whole email to a viewer with the PII class', async () => {
    const HoverCard = spec('P').HoverCard;
    const view = await renderSlot(<HoverCard refId="P-1" />);
    const card = within(
      await within(view.container).findByRole('article', { name: 'Person Jonas Weber' }),
    );
    expect(card.getByText('Email').nextSibling).toHaveTextContent('jonas@kestrel-robotics.example');
  });

  it('the deal card shows the company, the stage and the value', async () => {
    const HoverCard = spec('D').HoverCard;
    const view = await renderSlot(<HoverCard refId="D-8" />);
    const card = within(
      await within(view.container).findByRole('article', { name: 'Deal Northwind Logistics' }),
    );
    expect(card.getByText('Stage').nextSibling).toHaveTextContent('Pilot');
    expect(card.getByText('Value').nextSibling).toHaveTextContent(/\$[\d.]+k?\/mo/);
  });

  it('says so when the company cannot be read', async () => {
    const HoverCard = spec('C').HoverCard;
    const view = await renderSlot(<HoverCard refId="C-999" />);
    expect(await within(view.container).findByText('Unavailable')).toBeVisible();
  });
});

describe('CRM peeks (P5)', () => {
  it('a person opens as a compact card with a link to the person page', async () => {
    await open('/crm?peek=P-1');
    const peek = within(await screen.findByRole('dialog'));
    const card = within(await peek.findByRole('region', { name: 'Person Jonas Weber' }));
    expect(card.getByRole('link', { name: 'Kestrel Robotics' })).toHaveAttribute(
      'href',
      '/crm/companies/C-1',
    );
    expect(card.getByRole('link', { name: 'Open contact page' })).toHaveAttribute(
      'href',
      '/crm/people/P-1',
    );
  });

  it('a deal opens its company drawer', async () => {
    await open('/crm?peek=D-1');
    const drawer = await screen.findByRole('dialog', { name: 'Kestrel Robotics' });
    expect(await within(drawer).findByRole('heading', { name: 'Kestrel Robotics' })).toBeVisible();
    expect(mockCrm.deals.find((d) => d.key === 'D-1')?.company).toBe('C-1');
  });
});

describe('CRM search rows (P5)', () => {
  const item = (over: Partial<SearchItem>): SearchItem => ({
    ref: 'C-1',
    kind: 'company',
    title: 'Kestrel Robotics',
    subtitle: 'kestrel-robotics.example',
    highlights: { title: [[0, 7]], snippet: [] },
    chip: { status: 'inbound' },
    ...over,
  });

  const row = async (value: SearchItem) => {
    const { container } = render(
      <Suspense fallback={null}>
        <CrmSearchRow item={value} />
      </Suspense>,
    );
    await waitFor(() => {
      expect(container).not.toBeEmptyDOMElement();
    });
    return container;
  };

  it('a company row has the stage glyph, the name with the match marked, the domain and the key', async () => {
    const container = await row(item({}));
    expect(within(container).getByRole('img', { name: 'Inbound' })).toBeVisible();
    expect(container.querySelector('mark')).toHaveTextContent('Kestrel');
    expect(container).toHaveTextContent('Kestrel Robotics');
    expect(within(container).getByText('kestrel-robotics.example')).toBeVisible();
    expect(within(container).getByText('C-1')).toHaveClass('font-mono');
  });

  it('a deal row shows the deal stage glyph', async () => {
    const container = await row(
      item({ ref: 'D-6', kind: 'deal', subtitle: 'Deal · Demo', chip: { status: 'demo' } }),
    );
    expect(within(container).getByRole('img', { name: 'Demo' })).toBeVisible();
    expect(within(container).getByText('Deal · Demo')).toBeVisible();
  });

  it('a person row has no stage glyph and shows the role and company', async () => {
    const container = await row(
      item({
        ref: 'P-1',
        kind: 'person',
        title: 'Jonas Weber',
        subtitle: 'Head of Engineering · Kestrel Robotics',
        chip: { status: null },
      }),
    );
    expect(within(container).queryByRole('img', { name: 'Inbound' })).toBeNull();
    expect(within(container).getByText('Head of Engineering · Kestrel Robotics')).toBeVisible();
  });
});
