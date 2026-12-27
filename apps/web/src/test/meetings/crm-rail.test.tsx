import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { freezeClock, open, queryClient, setupMeetingsWorld } from './harness';

/* CRM in the details rail (CC3b S3, MTG-FR-06, -64, -65). */
setupMeetingsWorld();

const rail = () => screen.findByRole('complementary', { name: 'Meeting details' });
const section = async (name: string | RegExp) => {
  const aside = await rail();
  return within(
    (await within(aside).findByRole('heading', { name })).closest('section') as HTMLElement,
  );
};
const writesTo = (suffix: string) => mockMeetings.writes.filter((w) => w.path.endsWith(suffix));

describe('rail_shows_the_customer_section', () => {
  it('reads the type from the category: "Customer call", "Customer"', async () => {
    freezeClock();
    await open('/meetings/M-40');
    const type = await section('Meeting type');
    expect(await type.findByText('Customer call')).toBeVisible();
    expect(type.getByText('External')).toBeVisible();
  });

  it('lists the company by name with its relationship, and no id on its own', async () => {
    freezeClock();
    await open('/meetings/M-40');
    const customer = await section('Customer');
    expect(await customer.findByRole('link', { name: /Northwind/ })).toBeVisible();
    // The heading and the relationship label.
    expect(customer.getAllByText('Customer')).toHaveLength(2);
  });

  it('says Prospect for a prospect company', async () => {
    freezeClock();
    await open('/meetings/M-43');
    const customer = await section('Customer');
    expect(await customer.findByRole('link', { name: /Kestrel Robotics/ })).toBeVisible();
    expect(customer.getByText('Prospect')).toBeVisible();
  });

  it('has no Customer section for an internal meeting', async () => {
    freezeClock();
    await open('/meetings/M-41');
    const aside = within(await rail());
    await aside.findByText('Team meeting');
    expect(aside.queryByRole('heading', { name: 'Customer' })).toBeNull();
  });
});

describe('rail_participants_show_their_organisation', () => {
  it('shows the company name of an outside person whose domain a company owns', async () => {
    freezeClock();
    await open('/meetings/M-40');
    const people = await section(/^Participants/);
    expect(await people.findAllByText('Northwind')).toHaveLength(2);
    expect(people.queryByText('northwind.example')).toBeNull();
  });

  it('falls back to the domain when no company matches', async () => {
    freezeClock();
    await open('/meetings/M-46');
    const people = await section(/^Participants/);
    expect(await people.findByText('larkspur.example')).toBeVisible();
  });
});

describe('the Add to CRM prompt', () => {
  it('names the company and the domain, with Add and Not relevant', async () => {
    freezeClock();
    await open('/meetings/M-46');
    const prompt = await screen.findByRole('group', { name: 'Add to CRM' });
    expect(prompt).toHaveTextContent('Larkspur (larkspur.example) is not in the CRM');
    expect(within(prompt).getByRole('button', { name: 'Add' })).toBeEnabled();
    expect(within(prompt).getByRole('button', { name: 'Not relevant' })).toBeEnabled();
  });

  it('Add sends :addToCrm with the domain, then the prompt goes and the company shows', async () => {
    freezeClock();
    const user = userEvent.setup();
    await open('/meetings/M-46');
    const prompt = await screen.findByRole('group', { name: 'Add to CRM' });
    await user.click(within(prompt).getByRole('button', { name: 'Add' }));
    await waitFor(() => {
      expect(screen.queryByRole('group', { name: 'Add to CRM' })).toBeNull();
    });
    expect(writesTo(':addToCrm')).toHaveLength(1);
    expect(writesTo(':addToCrm')[0]?.body).toMatchObject({ domain: 'larkspur.example' });
    expect(writesTo(':addToCrm')[0]?.ifMatch).toMatch(/^"\d+"$/);
    expect(
      await (await section('Customer')).findByRole('link', { name: /Larkspur/ }),
    ).toBeVisible();
  });

  it('Not relevant sends :dismissCrmSuggestion and the prompt goes', async () => {
    freezeClock();
    const user = userEvent.setup();
    await open('/meetings/M-46');
    const prompt = await screen.findByRole('group', { name: 'Add to CRM' });
    await user.click(within(prompt).getByRole('button', { name: 'Not relevant' }));
    await waitFor(() => {
      expect(screen.queryByRole('group', { name: 'Add to CRM' })).toBeNull();
    });
    expect(writesTo(':dismissCrmSuggestion')).toHaveLength(1);
    expect(writesTo(':dismissCrmSuggestion')[0]?.body).toMatchObject({
      domain: 'larkspur.example',
    });
    expect(writesTo(':addToCrm')).toHaveLength(0);
  });

  it('is disabled with a reason for a viewer who may not decide', async () => {
    freezeClock();
    // Tom (member) is a participant of M-46 but not its owner (Maya).
    await open('/meetings/M-46', { user: 1 });
    const prompt = await screen.findByRole('group', { name: 'Add to CRM' });
    const add = within(prompt).getByRole('button', { name: 'Add' });
    expect(add).toBeDisabled();
    expect(within(prompt).getByRole('button', { name: 'Not relevant' })).toBeDisabled();
    expect(add).toHaveAccessibleDescription(/owner or an admin/i);
  });

  it('is not shown for a meeting with nothing to suggest', async () => {
    freezeClock();
    await open('/meetings/M-40');
    await section('Customer');
    expect(screen.queryByRole('group', { name: 'Add to CRM' })).toBeNull();
  });
});

describe('rail_survives_a_list_refetch', () => {
  it('keeps the rail after a list row replaced the detail companies with names', async () => {
    freezeClock();
    await open('/meetings/M-40');
    const customer = await section('Customer');
    expect(await customer.findByRole('link', { name: /Northwind/ })).toBeVisible();
    // What the shared ledger does when a summary row of the same version merges over the detail.
    const key = ['meetings', 'entity', 'M-40'];
    const detail = queryClient.getQueryData<Record<string, unknown>>(key);
    expect(detail).toBeDefined();
    act(() => {
      queryClient.setQueryData(key, { ...detail, companies: ['Northwind'] });
    });
    const people = await section(/^Participants/);
    expect(await people.findAllByText('Northwind')).toHaveLength(2);
    expect((await section('Customer')).getByText('Northwind')).toBeVisible();
  });
});
