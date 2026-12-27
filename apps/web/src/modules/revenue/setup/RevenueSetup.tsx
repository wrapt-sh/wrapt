import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useEffect, useRef, useState } from 'react';
import type { ModuleSetupProps } from '@/shell/sdk';
import {
  AnalyticsGate,
  Line,
  SetupFrame,
  SetupHead,
  SetupPanel,
  SetupState,
  StripeStep,
  useAccessStep,
  useStripeState,
  type SetupStep,
} from '@/shell/sdk/setup';
import { statusQuery } from '../api';
import { importLine, importOf, numbersReady, type ImportLine } from '../import-progress';
import type { RevenueStatus } from '../types';

/** How often the last screen looks how far the import is. */
const PROGRESS_REFRESH_MS = 4_000;

/**
 * Revenue's setup (PRD-15 section 5.5): who may see the numbers, the Stripe account, then the
 * import until the first numbers are there. A project with an account is in use already and is not
 * asked about.
 */
export function RevenueSetup(props: ModuleSetupProps) {
  const { again, onNotNeeded } = props;
  const stripe = useStripeState({ enabled: !again });
  // Decided once: connecting an account in the setup does not end it.
  const [asked, setAsked] = useState(again);
  const connected = (stripe.data?.sources.length ?? 0) > 0;
  if (!asked && stripe.data !== undefined && !connected) setAsked(true);
  useEffect(() => {
    if (asked) return;
    if (stripe.isError) onNotNeeded('unknown');
    else if (connected) onNotNeeded('in_use');
  }, [asked, connected, onNotNeeded, stripe.isError]);
  return asked ? (
    <AnalyticsGate title="Revenue" needs={['store', 'revenue']} again={again} onEnd={props.onEnd}>
      <Questions {...props} />
    </AnalyticsGate>
  ) : null;
}

function Questions({ again, project, onEnd }: ModuleSetupProps) {
  const access = useAccessStep({
    dataClass: 'revenue',
    title: 'Who may see revenue?',
    line: 'This covers revenue in every project the person can open.',
    reason: 'Chosen when Revenue was set up',
  });
  const stripe = useStripeState();
  const connected = (stripe.data?.sources.length ?? 0) > 0;
  if (access.pending) return null;

  const steps: SetupStep[] = [
    ...(access.step === null ? [] : [access.step]),
    {
      id: 'stripe',
      label: 'Stripe',
      content: (
        <>
          <SetupHead title="Connect Stripe">
            Revenue is calculated from your subscriptions, invoices and refunds.
          </SetupHead>
          <StripeStep project={project} />
        </>
      ),
      waiting: !connected,
    },
    {
      id: 'import',
      label: 'Import',
      next: 'Open Revenue',
      content: (
        <Importing
          again={again}
          onReady={() => {
            void onEnd('done');
          }}
        />
      ),
    },
  ];
  return <SetupFrame title="Revenue" steps={steps} again={again} onEnd={onEnd} />;
}

/**
 * The import until the first numbers are published; the page then opens by itself, on the first
 * setup also when they are there already.
 */
function Importing({ again, onReady }: { again: boolean; onReady: () => void }) {
  const status = useQuery({ ...statusQuery(), refetchInterval: PROGRESS_REFRESH_MS });
  const ready = numbersReady(status.data);
  // Opened again from the settings, old numbers close nothing: only an import it waited for does.
  const waited = useRef(!again);
  useEffect(() => {
    if (status.data === undefined) return;
    if (!ready) waited.current = true;
    else if (waited.current) onReady();
  }, [onReady, ready, status.data]);

  const { customers, payments, calculation } = linesOf(status.data, ready);
  return (
    <>
      {ready ? (
        <SetupHead title="Revenue is ready">Your Stripe history is imported.</SetupHead>
      ) : (
        <SetupHead title="Importing your Stripe history">
          You can leave. The numbers appear here when the first calculation is done.
        </SetupHead>
      )}
      <SetupPanel>
        <SetupState done={customers.done} title="Customers and subscriptions">
          {customers.text}
        </SetupState>
        <SetupState done={payments.done} title="Invoices and payments">
          {payments.text}
        </SetupState>
        <SetupState done={calculation.done} title="First calculation">
          {calculation.text}
        </SetupState>
      </SetupPanel>
      <Line tone="faint">
        MRR is what customers pay each month after discounts. Trials do not count.{' '}
        <Link to="/revenue/settings/$section" params={{ section: 'methodology' }} target="_blank">
          How it is calculated
        </Link>
      </Line>
    </>
  );
}

const WAITING: ImportLine = { done: false, text: 'Starting' };
const READ: ImportLine = { done: true, text: 'Read' };

function linesOf(
  status: RevenueStatus | undefined,
  ready: boolean,
): Record<'customers' | 'payments' | 'calculation', ImportLine> {
  const source = status?.sources.find((s) => s.last_backfill_at == null) ?? status?.sources[0];
  if (status === undefined || source === undefined)
    return {
      customers: WAITING,
      payments: WAITING,
      calculation: { done: false, text: 'Starts after the import' },
    };
  const progress = importOf(status, source);
  const imported = source.last_backfill_at != null;
  const stopped: ImportLine | null =
    source.status === 'invalid_credentials'
      ? { done: false, text: 'Stripe does not accept the key any more. Connect it again.' }
      : source.status === 'paused'
        ? { done: false, text: 'Paused. You can resume it in Revenue’s settings.' }
        : null;
  const line = (part: 'customers' | 'payments'): ImportLine => {
    if (imported) return READ;
    const now = progress === undefined ? WAITING : importLine(progress[part], progress.planned);
    return now.done ? now : (stopped ?? now);
  };
  const calculation: ImportLine = ready
    ? { done: true, text: 'Done' }
    : !imported
      ? { done: false, text: 'Starts after the import' }
      : status.in_flight_build != null
        ? { done: false, text: 'Running' }
        : status.checks_failing_since != null
          ? { done: false, text: 'It failed. Wrapt tries again by itself.' }
          : { done: false, text: 'Starts in a few minutes' };
  return { customers: line('customers'), payments: line('payments'), calculation };
}
