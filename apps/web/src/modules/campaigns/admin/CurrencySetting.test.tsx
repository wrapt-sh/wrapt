import { ApiError } from '@wrapt/api-client/query';
import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { problem, renderPage } from '../components/page-test-kit';
import { installServer, notify, requestsTo, respondWith, runAxe } from '../components/test-kit';
import type { OtherCurrencyRows } from '../types';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('../components/page-test-kit');
  return {
    ...kit.pageSdkMock(await importOriginal<Record<string, unknown>>()),
    // The real chip is itself a link.
    EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
      <a href={`/r/${refId}`}>{title ? `${refId} ${title}` : refId}</a>
    ),
    // The real prompt needs a router; this one keeps the step-up flow's contract.
    useStepUp: () => {
      const [required, setRequired] = useState(false);
      return {
        required,
        handle: (error: unknown) => {
          const stepUp = error instanceof ApiError && error.kind === 'step_up_required';
          if (stepUp) setRequired(true);
          return stepUp;
        },
        dismiss: () => {
          setRequired(false);
        },
        prompt: required ? <div role="alert">Confirm it&apos;s you</div> : null,
      };
    },
  };
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('../components/test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { CurrencySetting } = await import('./CurrencySetting');

installServer();
afterEach(cleanup);

const CURRENCY = '/api/v1/campaigns/currency';
const CHANGE = '/api/v1/campaigns/currency:change';

const ROWS: OtherCurrencyRows = {
  campaigns: [],
  spend: [
    {
      campaign_key: 'MC-2',
      spend_id: 's-1',
      date: '2026-10-09',
      amount: { amount_minor: 120000, currency: 'EUR' },
    },
  ],
  truncated: false,
};
const NONE: OtherCurrencyRows = { campaigns: [], spend: [], truncated: false };

interface State {
  currency: string;
  /** The admin rows of the current currency; `null` is what a non-admin gets. */
  rows: OtherCurrencyRows | null;
  /** The rows that differ from a previewed target; a target not listed has none. */
  preview?: Record<string, OtherCurrencyRows>;
  previewFails?: boolean;
  /** Answers the change with this status instead of changing. */
  changeStatus?: 403 | 409;
}

/** The Campaigns currency read (with its preview) and change, over one stateful currency. */
function serve(state: State = { currency: 'USD', rows: null }) {
  respondWith((request) => {
    if (request.method === 'GET' && request.path === CURRENCY) {
      const target = request.params.get('currency');
      if (target === null)
        return { body: { currency: state.currency, other_currency_rows: state.rows } };
      if (state.previewFails) return problem(500, 'internal');
      return {
        body: {
          currency: state.currency,
          other_currency_rows: state.rows === null ? null : (state.preview?.[target] ?? NONE),
        },
      };
    }
    if (request.method === 'POST' && request.path === CHANGE) {
      if (state.changeStatus === 403)
        return { status: 403, body: { code: 'step_up_required', status: 403 } };
      if (state.changeStatus === 409) return problem(409, 'campaigns.currency_rows_differ');
      state.currency = (request.body as { currency: string }).currency;
      return { body: { currency: state.currency, other_currency_rows: state.rows } };
    }
    return { body: {} };
  });
  return state;
}

const select = () => screen.findByRole('combobox', { name: 'Company currency' });

describe('CurrencySetting', () => {
  it('shows the current company currency and no warning until a change is chosen', async () => {
    serve({ currency: 'EUR', rows: null });
    renderPage(() => <CurrencySetting />);
    expect(await select()).toHaveValue('EUR');
    expect(screen.queryByRole('note')).toBeNull();
    expect(screen.queryByRole('button', { name: /Change to/ })).toBeNull();
  });

  it('warns before saving, and Cancel goes back without sending anything', async () => {
    serve({ currency: 'USD', rows: NONE });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    const warning = screen.getByRole('note');
    expect(warning).toHaveTextContent('Change the company currency from USD to EUR?');
    expect(warning).toHaveTextContent('does not convert existing amounts');
    expect(warning).toHaveTextContent('refused while any budget or spend row');
    await user.click(within(warning).getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('note')).toBeNull();
    expect(screen.getByRole('combobox', { name: 'Company currency' })).toHaveValue('USD');
    expect(requestsTo('POST', CHANGE)).toHaveLength(0);
  });

  it('reads the preview of the selected target and says nothing blocks it', async () => {
    serve({ currency: 'USD', rows: NONE });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    expect(await screen.findByText(/No row is in another currency than EUR/)).toBeInTheDocument();
    const previews = requestsTo('GET', CURRENCY).filter((r) => r.params.get('currency') === 'EUR');
    expect(previews.length).toBeGreaterThan(0);
    expect(screen.queryByRole('region', { name: 'Rows that block the change' })).toBeNull();
  });

  it('warns with the count and the list of the rows that differ from the target', async () => {
    serve({ currency: 'USD', rows: NONE, preview: { EUR: ROWS } });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    expect(await screen.findByText(/1 row is not in EUR/)).toBeInTheDocument();
    const list = await screen.findByRole('region', { name: 'Rows that block the change' });
    expect(within(list).getByRole('link', { name: /^MC-2/ })).toHaveAttribute('href', '/r/MC-2');
    expect(within(list).getByText('€1,200')).toBeInTheDocument();
    // Another target reads its own preview.
    await user.selectOptions(screen.getByRole('combobox', { name: 'Company currency' }), 'GBP');
    expect(await screen.findByText(/No row is in another currency than GBP/)).toBeInTheDocument();
    expect(screen.queryByRole('region', { name: 'Rows that block the change' })).toBeNull();
  });

  it('says so when the preview cannot be read, and still lets the server decide', async () => {
    serve({ currency: 'USD', rows: NONE, previewFails: true });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    expect(await screen.findByText(/could not be checked/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Change to EUR' })).toBeEnabled();
  });

  it('changes it with currency:change, then reads the new value', async () => {
    serve({ currency: 'USD', rows: NONE });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    await user.click(screen.getByRole('button', { name: 'Change to EUR' }));
    await waitFor(() => {
      expect(requestsTo('POST', CHANGE)).toHaveLength(1);
    });
    expect(requestsTo('POST', CHANGE)[0]?.body).toEqual({ currency: 'EUR' });
    expect(requestsTo('POST', CHANGE)[0]?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(notify).toHaveBeenCalledWith({ title: 'Company currency is now EUR' });
    await waitFor(() => {
      expect(screen.queryByRole('note')).toBeNull();
    });
    expect(screen.getByRole('combobox', { name: 'Company currency' })).toHaveValue('EUR');
  });

  it('shows the 409 currency_rows_differ inline with the rows, and keeps the choice open', async () => {
    serve({ currency: 'USD', rows: NONE, preview: { EUR: ROWS }, changeStatus: 409 });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    await user.click(await screen.findByRole('button', { name: 'Change to EUR' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Some budgets or spend rows are in another currency',
    );
    expect(
      await screen.findByRole('region', { name: 'Rows that block the change' }),
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Change to EUR' })).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'Company currency' })).toHaveValue('EUR');
  });

  it('asks for a recent sign-in when the change needs one', async () => {
    serve({ currency: 'USD', rows: NONE, changeStatus: 403 });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    await user.selectOptions(await select(), 'EUR');
    await user.click(screen.getByRole('button', { name: 'Change to EUR' }));
    expect(await screen.findByText("Confirm it's you")).toBeInTheDocument();
  });

  it('lists the rows in another currency, linked by key', async () => {
    serve({ currency: 'USD', rows: ROWS });
    renderPage(() => <CurrencySetting />);
    const panel = await screen.findByRole('region', { name: 'Rows in another currency' });
    expect(within(panel).getByText('1 excluded from totals')).toBeInTheDocument();
    expect(within(panel).getByRole('link', { name: /^MC-2/ })).toHaveAttribute('href', '/r/MC-2');
    expect(within(panel).getByText('€1,200')).toBeInTheDocument();
  });

  it('shows an empty list state when there are no rows in another currency', async () => {
    serve({ currency: 'USD', rows: { campaigns: [], spend: [], truncated: false } });
    renderPage(() => <CurrencySetting />);
    expect(await screen.findByText('No rows in another currency.')).toBeInTheDocument();
  });

  it('shows no list for a caller the server sent no rows to', async () => {
    serve({ currency: 'USD', rows: null });
    renderPage(() => <CurrencySetting />);
    await select();
    expect(screen.queryByRole('region', { name: 'Rows in another currency' })).toBeNull();
  });

  it('offers a retry when the currency cannot be read', async () => {
    let failing = true;
    respondWith((request) => {
      if (request.path !== CURRENCY) return { body: {} };
      return failing
        ? { status: 500, body: { type: 'x', title: 'Server error', status: 500 } }
        : { body: { currency: 'EUR', other_currency_rows: null } };
    });
    const user = userEvent.setup();
    renderPage(() => <CurrencySetting />);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Could not load the company currency',
    );
    failing = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await select()).toHaveValue('EUR');
  });

  it('has no serious axe violations', async () => {
    serve({ currency: 'USD', rows: ROWS, preview: { EUR: ROWS } });
    const user = userEvent.setup();
    const { container } = renderPage(() => <CurrencySetting />);
    await screen.findByRole('region', { name: 'Rows in another currency' });
    await user.selectOptions(await select(), 'EUR');
    await screen.findByRole('region', { name: 'Rows that block the change' });
    expect(await runAxe(container)).toEqual([]);
  });
});
