import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { StepUpPrompt, isStepUpRequired } from '../auth/StepUp';
import { connectionsQuery } from '../integrations/queries';
import type { Connection } from '../integrations/api';
import { useCurrentProject } from '../projects/selectors';
import { useShellServices } from '../services';
import { CopyButton, Field, OutLink, Problem, Soft } from '../setup/look/parts';
import { SetupPanel, SetupRow, SetupState } from './parts';
import { reloadPage } from './reload';
import {
  adoptStripeAccount,
  checkOwner,
  checkStripeKey,
  connectKey,
  grantRevenue,
  isAccessMissing,
  stripeOwnersQuery,
  stripeProblem,
  stripeSourcesQuery,
  stripeStateQuery,
} from './stripe';

/** Whether the server can read Stripe prices and which accounts the project has. */
export function useStripeState({ enabled = true }: { enabled?: boolean } = {}) {
  const { api } = useShellServices();
  return useQuery({ ...stripeStateQuery(api), enabled });
}

export interface StripeStepProps {
  /** The slug of the project that is being set up. */
  project: string;
}

/**
 * Connects the project's Stripe account (mockup `psStripe`), the same step in the CRM's and in
 * Revenue's setup. It says when an account is connected, and to a person who may not connect one,
 * who can. Heading and buttons are the setup's.
 */
export function StripeStep({ project }: StripeStepProps) {
  const { user } = useShellServices();
  const state = useStripeState();
  const source = state.data?.sources[0];
  if (source !== undefined) {
    return (
      <SetupPanel>
        <SetupState done title="Stripe is connected">
          {source.label}. Wrapt only reads it.
        </SetupState>
      </SetupPanel>
    );
  }
  return user.role === 'admin' ? <Connect project={project} /> : <AskAdmin project={project} />;
}

function AskAdmin({ project }: { project: string }) {
  const here = `${window.location.origin}/${project}${window.location.pathname.replace(`/${project}`, '')}?setup=1`;
  return (
    <SetupPanel>
      <SetupState done={false} title="A workspace administrator can connect it">
        Send them the link to this page. You can go on without it.
      </SetupState>
      <SetupRow>
        <span />
        <CopyButton text={here} label="Copy link" />
      </SetupRow>
    </SetupPanel>
  );
}

function Connect({ project }: { project: string }) {
  const { api, user } = useShellServices();
  const sources = useQuery(stripeSourcesQuery(api));
  const connections = useQuery(connectionsQuery(api));
  const owners = useQuery(stripeOwnersQuery(api));
  const refresh = () =>
    Promise.all([
      invalidateQueries({ queryKey: stripeOwnersQuery(api).queryKey }),
      invalidateQueries({ queryKey: stripeStateQuery(api).queryKey }),
      invalidateQueries({ queryKey: stripeSourcesQuery(api).queryKey }),
      invalidateQueries({ queryKey: connectionsQuery(api).queryKey }),
    ]);
  const access = useMutation({
    mutationFn: () => grantRevenue(api, user.id),
    onSuccess: reloadPage,
    retry: false,
  });
  if (sources.isPending || connections.isPending || owners.isPending)
    return <SetupPanel>{null}</SetupPanel>;
  if (isAccessMissing(sources.error)) {
    return (
      <SetupPanel>
        <SetupState done={false} title="You need access to revenue first">
          Stripe holds your customers and what they pay. You give yourself access here; nobody else
          gets it.
        </SetupState>
        {isStepUpRequired(access.error) ? (
          <StepUpPrompt onDismiss={access.reset} />
        ) : access.isError ? (
          <Problem>{stripeProblem(access.error, 'That did not work. Try again.')}</Problem>
        ) : null}
        <SetupRow>
          <span />
          <Soft
            strong
            disabled={access.isPending || access.isSuccess}
            onClick={() => {
              access.mutate();
            }}
          >
            Give me access
          </Soft>
        </SetupRow>
      </SetupPanel>
    );
  }
  // A connection that no project uses yet: one made in the settings, or a run that broke off.
  const used = new Set((sources.data?.items ?? []).map((s) => s.stripe_account_id));
  const isElsewhere = (account: string) => {
    const owner = owners.data?.get(account);
    return owner !== undefined && owner.slug !== project;
  };
  const spare = (connections.data ?? []).filter(
    (c) =>
      c.provider === 'stripe' &&
      c.scope_kind === 'org' &&
      c.status === 'active' &&
      !used.has(c.external_account_id) &&
      !isElsewhere(c.external_account_id),
  );
  return <KeyForm project={project} spare={spare} onChanged={refresh} />;
}

type Attempt = { connection: Connection } | { accountId: string; key: string };

function KeyForm({
  project,
  spare,
  onChanged,
}: {
  project: string;
  spare: readonly Connection[];
  onChanged: () => Promise<unknown>;
}) {
  const { api } = useShellServices();
  const current = useCurrentProject();
  const [accountId, setAccountId] = useState('');
  const [key, setKey] = useState('');
  const [invalid, setInvalid] = useState<{ accountId?: string; key?: string }>({});
  const [help, setHelp] = useState(false);
  const [another, setAnother] = useState(false);
  const connect = useMutation({
    mutationFn: async (attempt: Attempt) => {
      await checkOwner(
        api,
        project,
        'connection' in attempt ? attempt.connection.external_account_id : attempt.accountId,
      );
      const connection =
        'connection' in attempt
          ? attempt.connection
          : await connectKey(api, {
              ...attempt,
              label: current?.name ?? 'Stripe',
              currency: current?.currency,
            });
      await adoptStripeAccount(api, project, connection);
    },
    // Also after a failure: the key may be saved already, and is then offered instead of the form.
    onSettled: onChanged,
    retry: false,
  });
  const submit = () => {
    const wrong = checkStripeKey({ accountId, key });
    setInvalid(wrong);
    if (wrong.accountId === undefined && wrong.key === undefined && !connect.isPending) {
      connect.mutate({ accountId: accountId.trim(), key: key.trim() });
    }
  };
  // Enter in a field connects; the setup's own button waits until an account is connected.
  const onKeyDown = (event: React.KeyboardEvent) => {
    if (event.key !== 'Enter') return;
    event.preventDefault();
    submit();
  };
  const failure = isStepUpRequired(connect.error) ? (
    <StepUpPrompt onDismiss={connect.reset} />
  ) : connect.isError ? (
    <Problem>{stripeProblem(connect.error, 'That did not work. Try again.')}</Problem>
  ) : null;

  const change = (to: boolean) => {
    connect.reset();
    setAnother(to);
  };
  if (spare.length > 0 && !another) {
    return (
      <SetupPanel>
        <SetupState
          done
          title={
            spare.length === 1
              ? 'An account is connected already'
              : 'Accounts are connected already'
          }
        >
          No project uses {spare.length === 1 ? 'it' : 'them'} yet.
        </SetupState>
        <ul className="ps-accounts" aria-label="Connected accounts">
          {spare.map((account) => (
            <li key={account.id} className="ps-line">
              <span>
                <b>{account.display_name}</b>
                <span className="mono">{account.external_account_id}</span>
              </span>
              <Soft
                strong
                disabled={connect.isPending}
                aria-label={`Use it here: ${account.display_name}`}
                onClick={() => {
                  connect.mutate({ connection: account });
                }}
              >
                Use it here
              </Soft>
            </li>
          ))}
        </ul>
        {failure}
        <SetupRow>
          <Soft
            disabled={connect.isPending}
            onClick={() => {
              change(true);
            }}
          >
            Connect another account
          </Soft>
        </SetupRow>
      </SetupPanel>
    );
  }
  return (
    <SetupPanel>
      <Field
        id="setup-stripe-account"
        label="Account ID"
        value={accountId}
        onValue={setAccountId}
        placeholder="acct_…"
        mono
        data-first-field=""
        error={invalid.accountId}
        onKeyDown={onKeyDown}
      />
      <Field
        id="setup-stripe-key"
        label="Restricted key"
        type="password"
        value={key}
        onValue={setKey}
        placeholder="rk_live_…"
        mono
        hint="It only needs to read. Wrapt never changes anything in Stripe."
        error={invalid.key}
        onKeyDown={onKeyDown}
      />
      {failure}
      <SetupRow>
        <Soft
          aria-expanded={help}
          onClick={() => {
            setHelp((now) => !now);
          }}
        >
          {help ? 'Hide the steps' : 'Where do I find these?'}
        </Soft>
        <Soft strong disabled={connect.isPending} onClick={submit}>
          {connect.isPending ? 'Connecting…' : 'Connect'}
        </Soft>
      </SetupRow>
      {help ? <Help /> : null}
      {spare.length > 0 ? (
        <SetupRow>
          <Soft
            disabled={connect.isPending}
            onClick={() => {
              change(false);
            }}
          >
            Use a connected account
          </Soft>
        </SetupRow>
      ) : null}
    </SetupPanel>
  );
}

/** Where Stripe shows the account ID, and how its page makes a key that can only read. */
const Help = () => (
  <>
    <ol className="ob3-how">
      <li>
        Copy the <b>Account ID</b> from your Stripe account settings.
      </li>
      <li>
        On the API keys page, choose <b>Create secret key</b>, then <b>custom permissions</b>.
      </li>
      <li>
        Set these to <b>Read</b> and leave the rest at None: Customers, Products, Prices,
        Subscriptions, Invoices, Charges and Refunds, Credit notes, Balance, Checkout Sessions,
        Events.
      </li>
    </ol>
    <SetupRow>
      <OutLink href="https://dashboard.stripe.com/settings/account">Account settings</OutLink>
      <OutLink href="https://dashboard.stripe.com/apikeys">API keys</OutLink>
    </SetupRow>
  </>
);
