import { Button } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { usePluginEnabled } from '@/shell/sdk';
import {
  acceptSuggestion,
  linkCustomer,
  unlinkCustomer,
  unmappedQuery,
  type CompanyHit,
} from '../../api';
import { moneyFull } from '../../format';
import type { CustomerLink, LinkResult, LinkSuggestion, UnmappedCustomer } from '../../types';
import { Panel, Table, TD, TH } from '../Panel';
import { Faint, LoadError, Loading } from '../parts';
import { CompanyCombobox } from './CompanyCombobox';
import { describeError, InlineError, ReadOnlyNote, Result, useRevenueAdmin } from './kit';

/** The customer's name; never its Stripe id. */
const nameOf = (customer: UnmappedCustomer): string => customer.name ?? 'Unnamed customer';

const suggestionName = (s: LinkSuggestion): string =>
  s.company?.name ?? s.account_ref ?? 'this candidate';

const percent = (score: number | null | undefined): string | null =>
  score == null ? null : `${String(Math.round(score * 100))}%`;

/** Only manual parts can be removed; automatic mappings are derived again (ADR-0075). */
const hasManualLink = (customer: UnmappedCustomer): boolean =>
  customer.link?.account_method === 'manual' || customer.link?.company_method === 'manual';

/** What is linked already, in words. */
function linkParts(link: CustomerLink): string {
  const parts = [link.company?.name, link.account_ref ? `account ${link.account_ref}` : null];
  return parts.filter(Boolean).join(' · ');
}

function linkWords(customer: UnmappedCustomer): string {
  return (customer.link && linkParts(customer.link)) || 'Not linked';
}

type Action =
  | { kind: 'accept'; customer: UnmappedCustomer; suggestion: LinkSuggestion }
  | { kind: 'link'; customer: UnmappedCustomer; company: CompanyHit }
  | { kind: 'unlink'; customer: UnmappedCustomer };

const target = (customer: UnmappedCustomer) => ({
  source: customer.source,
  customer_id: customer.customer_id,
});

function run(action: Action) {
  switch (action.kind) {
    case 'accept':
      return acceptSuggestion(target(action.customer), { suggestion_id: action.suggestion.id });
    case 'link':
      return linkCustomer(target(action.customer), { company_key: action.company.key });
    case 'unlink':
      return unlinkCustomer(target(action.customer));
  }
}

function done(action: Action, result: LinkResult | undefined): string {
  const name = nameOf(action.customer);
  switch (action.kind) {
    case 'accept':
      return `Linked ${name} to ${suggestionName(action.suggestion)}.`;
    case 'link':
      return `Linked ${name} to ${action.company.name}.`;
    case 'unlink': {
      const rest = result?.link ? linkParts(result.link) : '';
      return rest
        ? `Removed the manual link of ${name}. The automatic mapping remains: ${rest}.`
        : `Removed the manual link of ${name}. Nothing is linked now.`;
    }
  }
}

/**
 * Settings: Mapping (DT7c-b S4, ADR-0075). The Unmapped queue, largest MRR first: accept a
 * suggestion, link a customer to a CRM company by hand, or remove a link. Each action calls the
 * API, says what happened and refreshes the queue. Customers appear by name, never by Stripe id.
 */
export function MappingSettings() {
  const admin = useRevenueAdmin();
  // Linking a customer to a company needs the CRM plugin (PL7).
  const crm = usePluginEnabled('crm');
  const queue = useQuery(unmappedQuery());
  const [notice, setNotice] = useState<string | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [linking, setLinking] = useState<string | null>(null);
  const act = useMutation({
    mutationFn: run,
    onMutate: () => {
      setNotice(null);
      setFailure(null);
    },
    onSuccess: (result, action) => {
      setNotice(done(action, result));
      setLinking(null);
    },
    onError: (error, action) => {
      setFailure(
        `${nameOf(action.customer)} was not changed. ${describeError(error, 'The server could not do that.')}`,
      );
    },
  });
  const items = queue.data?.items;
  const picking = items?.find((c) => c.customer_id === linking);
  return (
    <div className="grid gap-4" data-revenue-settings="mapping">
      <Panel title="Unmapped customers" note="Largest MRR first">
        {admin ? null : <ReadOnlyNote>Only revenue admins link customers.</ReadOnlyNote>}
        {notice ? <Result>{notice}</Result> : null}
        {failure ? <InlineError className="mb-3">{failure}</InlineError> : null}
        {!items ? (
          queue.isError ? (
            <LoadError what="The Unmapped queue" />
          ) : (
            <Loading />
          )
        ) : items.length === 0 ? (
          <p className="text-fg-3">Every customer is mapped.</p>
        ) : (
          <Table>
            <thead>
              <tr>
                <th className={TH}>Customer</th>
                <th className={`${TH} text-right`}>MRR</th>
                <th className={TH}>Linked to</th>
                <th className={TH}>Suggestions</th>
                <th className={TH}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((customer) => (
                <tr key={`${customer.source}/${customer.customer_id}`} className="group/row">
                  <td className={TD}>{nameOf(customer)}</td>
                  <td className={`${TD} text-right tabular-nums`}>
                    {moneyFull(customer.mrr_cents, customer.currency)}
                  </td>
                  <td className={`${TD} text-fg-2`}>{linkWords(customer)}</td>
                  <td className={TD}>
                    {customer.suggestions.length === 0 ? (
                      <span className="text-fg-3">None</span>
                    ) : (
                      <ul className="grid gap-1">
                        {customer.suggestions.map((suggestion) => (
                          <li key={suggestion.id} className="flex items-center gap-2">
                            <span>{suggestionName(suggestion)}</span>
                            {percent(suggestion.score) ? (
                              <Faint>{percent(suggestion.score)}</Faint>
                            ) : null}
                            <Button
                              variant="ghost"
                              size="sm"
                              aria-label={`Accept ${suggestionName(suggestion)}`}
                              disabled={!admin || act.isPending}
                              onClick={() => {
                                act.mutate({ kind: 'accept', customer, suggestion });
                              }}
                            >
                              Accept
                            </Button>
                          </li>
                        ))}
                      </ul>
                    )}
                  </td>
                  <td className={TD}>
                    <div className="flex items-center justify-end gap-1">
                      {crm ? (
                        <Button
                          variant="ghost"
                          size="sm"
                          disabled={!admin || act.isPending}
                          onClick={() => {
                            setLinking(customer.customer_id);
                          }}
                        >
                          Link to company
                        </Button>
                      ) : null}
                      {hasManualLink(customer) ? (
                        <Button
                          variant="ghost"
                          size="sm"
                          disabled={!admin || act.isPending}
                          onClick={() => {
                            act.mutate({ kind: 'unlink', customer });
                          }}
                        >
                          Unlink
                        </Button>
                      ) : null}
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </Table>
        )}
      </Panel>
      {picking && crm ? (
        <Panel
          title={`Link ${nameOf(picking)}`}
          note="Search the CRM's companies"
          actions={
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                setLinking(null);
              }}
            >
              Cancel
            </Button>
          }
        >
          <CompanyCombobox
            label="Search companies"
            onPick={(company) => {
              act.mutate({ kind: 'link', customer: picking, company });
            }}
          />
        </Panel>
      ) : null}
    </div>
  );
}
