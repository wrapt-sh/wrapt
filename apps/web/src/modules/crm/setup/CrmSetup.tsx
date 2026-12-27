import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useEffect, useState } from 'react';
import { useCurrentUser, usePluginEnabled, type ModuleSetupProps } from '@/shell/sdk';
import {
  CardChoices,
  IconBox,
  Label,
  Line,
  SetupActions,
  SetupCheck,
  SetupChecks,
  SetupFrame,
  SetupHead,
  SetupPanel,
  SetupSelect,
  SetupState,
  Soft,
  StripeStep,
  useStripeState,
  type SetupStep,
} from '@/shell/sdk/setup';
import { companyRowsQuery, fieldsQuery, pipelineQuery } from '../api';
import {
  countableFields,
  isRuleSet,
  NO_RULE,
  offerProducts,
  productsOf,
  type OfferedProduct,
} from '../model/pricing-rule';
import {
  catalogPricesQuery,
  pricingProblem,
  savePricing,
  type CountedField,
  type PricingRule,
} from '../pricing-api';
import type { Pipeline } from '../types';
import { useProjectCurrency } from '../use-project-currency';

/**
 * The CRM's setup (PRD-15 section 5.5): where deal values come from and, with Stripe, which
 * products a deal can use. A CRM that holds companies or a pricing rule is in use already and is
 * not asked about.
 */
export function CrmSetup(props: ModuleSetupProps) {
  const { again, onNotNeeded } = props;
  const pipeline = useQuery(pipelineQuery());
  const companies = useQuery({ ...companyRowsQuery({ limit: 1 }), enabled: !again });
  // Decided once: what the setup itself saves does not end it.
  const [asked, setAsked] = useState(false);
  const known = pipeline.data !== undefined && (again || companies.data !== undefined);
  const inUse =
    !again && (isRuleSet(pipeline.data?.pricing) || (companies.data?.items.length ?? 0) > 0);
  if (known && !inUse && !asked) setAsked(true);
  const failed = pipeline.isError || (!again && companies.isError);
  useEffect(() => {
    if (asked) return;
    if (failed) onNotNeeded('unknown');
    else if (known && inUse) onNotNeeded('in_use');
  }, [asked, failed, inUse, known, onNotNeeded]);
  return asked && pipeline.data !== undefined ? (
    <Questions {...props} pipeline={pipeline.data} />
  ) : null;
}

type Source = 'stripe' | 'manual';

/** Whether Stripe prices can be chosen, and why not. */
function useStripeChoice() {
  const plugin = usePluginEnabled('revenue');
  const state = useStripeState({ enabled: plugin });
  const why = !plugin
    ? 'Stripe prices need Revenue, which is off on this server.'
    : state.isError
      ? 'Stripe prices cannot be read right now. You can choose them later in the CRM’s settings.'
      : state.data?.available === false
        ? 'Stripe prices need analytics, which is off on this server.'
        : null;
  return {
    pending: plugin && state.isPending,
    why,
    connected: why === null && (state.data?.sources ?? []).length > 0,
  };
}

/** The rule the questions start from, with the version it had: they are saved together. */
interface Base {
  rule: PricingRule;
  version: number;
}
const baseOf = (pipeline: Pipeline): Base => ({
  rule: pipeline.pricing ?? NO_RULE,
  version: pipeline.version,
});

const keyOfField = (field: CountedField) => `${field.entity}:${field.key}`;

function Questions({ again, project, onEnd, pipeline }: ModuleSetupProps & { pipeline: Pipeline }) {
  const user = useCurrentUser();
  const navigate = useNavigate();
  const stripe = useStripeChoice();
  const currency = useProjectCurrency();
  // Kept while the page refreshes: an answer is only saved over the rule it was given for.
  const [base, setBase] = useState(() => baseOf(pipeline));
  const [outdated, setOutdated] = useState(false);
  const saved = base.rule;
  const [picked, setPicked] = useState<Source | null>(null);
  const [chosen, setChosen] = useState<ReadonlySet<string> | null>(null);
  /** The chosen field; `undefined` while nobody touched the question. */
  const [counted, setCounted] = useState<CountedField | null | undefined>(undefined);
  const startFrom = (next: Base) => {
    setBase(next);
    setChosen(null);
    setCounted(undefined);
  };
  if (outdated && pipeline.version !== base.version) {
    setOutdated(false);
    startFrom(baseOf(pipeline));
  }
  const connected = stripe.connected;
  const source: Source =
    stripe.why !== null ? 'manual' : (picked ?? (again ? saved.mode : 'stripe'));

  const prices = useQuery({
    ...catalogPricesQuery({ currency }),
    enabled: connected && source === 'stripe',
    // A new account is still being read: its products appear by themselves.
    refetchInterval: (query) => (productsOf(query.state.data ?? []).length === 0 ? 4000 : false),
    retry: false,
  });
  const fields = useQuery({ ...fieldsQuery(), enabled: source === 'stripe' });

  if (stripe.pending) return null;

  const products = productsOf(prices.data ?? []);
  const offered = new Set(
    chosen ??
      (saved.mode === 'stripe'
        ? (saved.offer ?? []).map((o) => o.product_id)
        : products.map((p) => p.id)),
  );
  const listed = products.filter((p) => offered.has(p.id));
  const countable = countableFields(fields.data ?? []);
  // Untouched, the saved field stays, also when the list of fields cannot be read.
  const countedField = counted === undefined ? (saved.counted_field ?? null) : counted;

  const save = async (rule: PricingRule) => {
    try {
      startFrom(baseOf(await savePricing(rule, base.version, pipeline.slug)));
    } catch (error) {
      if (pricingProblem(error).kind === 'conflict') setOutdated(true);
      throw error;
    }
  };
  const describe = (error: unknown) => {
    const { kind, messages } = pricingProblem(error);
    return kind === 'conflict'
      ? 'Somebody else changed this in the meantime. These are their choices now.'
      : messages[0];
  };

  const steps: SetupStep[] = [
    {
      id: 'values',
      label: 'Deal values',
      content: (
        <>
          <SetupHead title="Where do deal values come from?">
            You can change this later in the CRM’s settings.
          </SetupHead>
          <CardChoices<Source>
            label="Where deal values come from"
            value={source}
            onChange={setPicked}
            options={[
              {
                value: 'stripe',
                icon: <IconBox name="boxes" />,
                title: 'Stripe prices',
                line: 'Pick a price on a deal. Wrapt works out the value as Stripe would bill it.',
                disabled: stripe.why !== null,
              },
              {
                value: 'manual',
                icon: <IconBox name="plus" />,
                title: 'Typed on each deal',
                line: 'Write the value yourself. Nothing to connect.',
              },
            ]}
          />
          {stripe.why === null ? null : <Line tone="faint">{stripe.why}</Line>}
        </>
      ),
      describe,
      // Stripe prices are saved with the products, which the server needs for them.
      ...(source === 'manual' && saved.mode === 'stripe'
        ? { onNext: () => save({ ...saved, mode: 'manual' }) }
        : {}),
    },
  ];
  if (source === 'stripe' && connected) {
    steps.push({
      id: 'stripe',
      view: 'products',
      label: 'Products',
      content: (
        <>
          <SetupHead title="What do you sell?">
            These are the products in Stripe. New prices of a chosen product appear by themselves.
          </SetupHead>
          <SetupPanel>
            {prices.isError ? (
              <SetupState done={false} title="The products cannot be read right now">
                Wrapt keeps trying. You can go on and choose them later.
              </SetupState>
            ) : products.length === 0 ? (
              <SetupState done={false} title="Reading your products">
                This can take a few minutes. Only active prices in {currency.toUpperCase()} can be
                used. You can go on and choose them later.
              </SetupState>
            ) : (
              <Products
                products={products}
                offered={offered}
                onChange={setChosen}
                countable={countable}
                counted={countedField}
                onCounted={setCounted}
              />
            )}
          </SetupPanel>
        </>
      ),
      ...(products.length === 0 ? { later: 'Choose later' } : {}),
      waiting: listed.length === 0,
      describe,
      onNext: () => save(offerProducts(saved, products, offered, countedField)),
    });
  } else if (source === 'stripe') {
    const mayConnect = user.role === 'admin';
    steps.push({
      id: 'stripe',
      view: 'connect',
      label: 'Stripe',
      content: (
        <>
          {mayConnect ? (
            <SetupHead title="Connect Stripe">
              Wrapt reads your products and prices from it.
            </SetupHead>
          ) : (
            <SetupHead title="Stripe is not connected yet">
              A workspace administrator has to connect it. Until then you type the value on each
              deal.
            </SetupHead>
          )}
          <StripeStep project={project} />
        </>
      ),
      ...(mayConnect ? { waiting: true, later: 'Connect later' } : {}),
    });
  }
  const usesStripe = source === 'stripe' && saved.mode === 'stripe' && connected;
  steps.push({
    id: 'end',
    label: 'Ready',
    next: 'Open the CRM',
    content: (
      <>
        <SetupHead title="The CRM is ready">
          {usesStripe
            ? 'Deals use your Stripe prices.'
            : source === 'manual'
              ? 'You type the value on each deal.'
              : connected
                ? 'You type the value on each deal until you choose products.'
                : 'You type the value on each deal until Stripe is connected.'}
        </SetupHead>
        <SetupActions>
          <Soft
            onClick={() => {
              void onEnd('done')
                .then(() => navigate({ to: '/crm', search: { new: 1 } }))
                .catch(() => undefined);
            }}
          >
            Add a company
          </Soft>
        </SetupActions>
      </>
    ),
  });
  return <SetupFrame title="the CRM" steps={steps} again={again} onEnd={onEnd} />;
}

function Products({
  products,
  offered,
  onChange,
  countable,
  counted,
  onCounted,
}: {
  products: readonly OfferedProduct[];
  offered: ReadonlySet<string>;
  onChange: (offered: ReadonlySet<string>) => void;
  countable: ReturnType<typeof countableFields>;
  counted: CountedField | null;
  onCounted: (field: CountedField | null) => void;
}) {
  // The saved field is a choice also while the list does not have it.
  const listed = counted === null || countable.some((f) => keyOfField(f) === keyOfField(counted));
  const fields = listed ? countable : [...countable, { ...counted, label: counted.key }];
  return (
    <>
      <Label>Products a deal can use</Label>
      <SetupChecks label="Products a deal can use">
        {products.map((product) => (
          <SetupCheck
            key={product.id}
            title={product.name}
            checked={offered.has(product.id)}
            onChange={(on) => {
              const next = new Set(offered);
              if (on) next.add(product.id);
              else next.delete(product.id);
              onChange(next);
            }}
          >
            {product.prices === 1 ? '1 price' : `${String(product.prices)} prices`}
          </SetupCheck>
        ))}
      </SetupChecks>
      <SetupSelect
        id="crm-setup-count"
        label="What does a quantity count?"
        hint="Used as the default quantity of a deal."
        value={counted === null ? '' : keyOfField(counted)}
        onChange={(value) => {
          const field = fields.find((f) => keyOfField(f) === value);
          onCounted(field === undefined ? null : { entity: field.entity, key: field.key });
        }}
        options={[
          ...fields.map((f) => ({
            value: keyOfField(f),
            label: `${f.label} (${f.entity} field)`,
          })),
          { value: '', label: 'Nothing: type it on each deal' },
        ]}
      />
    </>
  );
}
