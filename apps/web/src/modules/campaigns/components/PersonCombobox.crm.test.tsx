import { cleanup, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { installServer, makeCampaign, renderWithQuery, requestsTo, respondWith } from './test-kit';

const mocks = vi.hoisted(() => ({ asked: [] as string[], crm: true }));

// The install state of the CRM (PL7): the SDK hook answers from the test and records what it was
// asked, so the pickers are proven to gate on the `crm` plugin and nothing else.
vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return {
    ...kit.sdkMock(await importOriginal<Record<string, unknown>>()),
    usePluginEnabled: (plugin: string) => {
      mocks.asked.push(plugin);
      return plugin === 'crm' ? mocks.crm : true;
    },
  };
});

const { AddLeadDialog } = await import('./AddLeadDialog');

installServer();
beforeEach(() => {
  mocks.asked = [];
  mocks.crm = true;
  respondWith(() => ({ body: { items: [], next_cursor: null } }));
});
afterEach(cleanup);

describe('Campaigns person picker with the CRM off (PL7)', () => {
  it('offers the search while the CRM is enabled', async () => {
    renderWithQuery(<AddLeadDialog campaign={makeCampaign('MC-1')} open onOpenChange={vi.fn()} />);
    const box = await screen.findByRole<HTMLInputElement>('combobox', { name: 'CRM person' });
    expect(box.disabled).toBe(false);
    expect(mocks.asked).toContain('crm');
  });

  it('disables the picker and asks the CRM for nothing while the CRM is not enabled', async () => {
    mocks.crm = false;
    renderWithQuery(<AddLeadDialog campaign={makeCampaign('MC-1')} open onOpenChange={vi.fn()} />);
    const box = await screen.findByRole<HTMLInputElement>('combobox', { name: 'CRM person' });
    expect(box.disabled).toBe(true);
    expect(box.placeholder).toBe('The CRM is not enabled');
    expect(requestsTo('GET', '/api/v1/people')).toHaveLength(0);
    const button = screen.getByRole<HTMLButtonElement>('button', { name: 'Link person' });
    expect(button.disabled).toBe(true);
  });
});
