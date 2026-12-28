import { useState } from 'react';
import type { ModuleSetupProps } from '@/shell/sdk';
import {
  AnalyticsGate,
  CardChoices,
  ConnectPanel,
  Field,
  IconBox,
  Label,
  Options,
  SetupFrame,
  SetupHead,
  SetupPanel,
  SetupSelect,
  asksFirst,
  hostOf,
  mainHostOf,
  noteStarted,
  propertyProblem,
  startedSetup,
  useSetupProperty,
  type CardChoice,
  type SetupProperty,
  type SetupPropertyState,
  type SetupStep,
} from '@/shell/sdk/setup';
import { FirstEvent, useFirstEvent } from './FirstEvent';

/**
 * Product analytics' setup (PRD-15 section 5.5): which app, where its events come from, how they
 * reach this server, and the first one. A project that has an app is in use already.
 */
export function ProductSetup(props: ModuleSetupProps) {
  const { again, project, onNotNeeded, onEnd } = props;
  const app = useSetupProperty({ module: 'product', again, project, onNotNeeded });
  return app.asked ? (
    <AnalyticsGate
      title="Product analytics"
      needs={['store', 'collector']}
      again={again}
      onEnd={onEnd}
    >
      <Questions {...props} app={app} />
    </AnalyticsGate>
  ) : null;
}

type Source = 'browser' | 'server' | 'both';
const isSource = (value: unknown): value is Source =>
  value === 'browser' || value === 'server' || value === 'both';

/** The answer that keeps the people of a site and of the app apart. */
const APART = '';

function Questions({
  again,
  project,
  onEnd,
  app: { property, here, save, createKey },
}: ModuleSetupProps & { app: SetupPropertyState }) {
  const current = property === undefined ? undefined : mainHostOf(property);
  const sites = here.filter((p) => p.kind === 'web');
  const [address, setAddress] = useState(current ?? '');
  const [site, setSite] = useState(sites[0]?.slug ?? APART);
  const [source, setSource] = useState<Source>(() => {
    const before = startedSetup(project, 'product')['source'];
    return isSource(before) ? before : 'both';
  });
  const [secret, setSecret] = useState<string>();
  const event = useFirstEvent(property);
  const host = hostOf(address);
  const browser = source !== 'server';

  const saveApp = async () => {
    if (host === null) return;
    // The app goes by its address; a name that somebody gave it stays.
    const named = property !== undefined && property.name !== current;
    const made = await save({
      kind: 'app',
      host,
      name: named ? property.name : host,
      ...(property === undefined ? firstAnswers(sites.find((s) => s.slug === site)) : {}),
    });
    if (made !== undefined) setSecret(made);
    setAddress(host);
  };

  const steps: SetupStep[] = [
    {
      id: 'app',
      label: 'App',
      content: (
        <>
          <SetupHead title="Which app?">The address where people use your product.</SetupHead>
          <SetupPanel>
            <Field
              id="setup-product-address"
              label="Address"
              value={address}
              onValue={setAddress}
              placeholder="app.acme.example"
              inputMode="url"
              data-first-field=""
            />
            {property !== undefined ? (
              <SharedPeople app={property} sites={sites} />
            ) : host === null ? null : (
              <SamePeople sites={sites} value={site} onChange={setSite} />
            )}
          </SetupPanel>
        </>
      ),
      waiting: host === null,
      onNext: saveApp,
      describe: propertyProblem,
    },
    {
      id: 'source',
      label: 'Events',
      content: (
        <>
          <SetupHead title="Where do events come from?">
            What people do in your app, such as “report created”.
          </SetupHead>
          <CardChoices
            label="Where events come from"
            value={source}
            options={SOURCES}
            onChange={setSource}
          />
        </>
      ),
      onNext: () => {
        noteStarted(project, 'product', { source });
        return Promise.resolve();
      },
    },
    ...(browser
      ? [
          {
            id: 'connect',
            label: 'Connect',
            content: (
              <>
                <SetupHead title="Connect your app">
                  Two small changes. Events then reach Wrapt through your own address.
                </SetupHead>
                <ConnectPanel
                  what="app"
                  host={current ?? host ?? ''}
                  browserKey={property?.browser_keys[0]?.key}
                />
              </>
            ),
          },
        ]
      : []),
    {
      id: 'event',
      label: 'First event',
      next: event.name === undefined ? 'I’ll do it later' : 'Open Product analytics',
      content: (
        <FirstEvent
          state={event}
          browser={browser}
          server={source !== 'browser'}
          asks={
            property !== undefined && asksFirst(property.consent_policy)
              ? property.consent_policy
              : undefined
          }
          secret={secret}
          onMakeKey={async () => {
            setSecret(await createKey());
          }}
        />
      ),
    },
  ];
  return <SetupFrame title="Product analytics" steps={steps} again={again} onEnd={onEnd} />;
}

/** What a new app takes from the site whose visitors its users are. */
const firstAnswers = (site: SetupProperty | undefined) => ({
  with: site,
  timezone: site?.timezone ?? Intl.DateTimeFormat().resolvedOptions().timeZone,
});

const nameOfSite = (site: SetupProperty): string => mainHostOf(site) ?? site.name;

/** Whether the app counts the same people as a site. Without a site there is nothing to ask. */
function SamePeople({
  sites,
  value,
  onChange,
}: {
  sites: readonly SetupProperty[];
  value: string;
  onChange: (slug: string) => void;
}) {
  const [only, ...others] = sites;
  if (only === undefined) return null;
  const hint = 'You cannot change this later.';
  if (others.length > 0)
    return (
      <SetupSelect
        id="setup-product-site"
        label="Do its users also visit one of your sites?"
        hint={hint}
        value={value}
        options={[
          ...sites.map((s) => ({ value: s.slug, label: `${nameOfSite(s)}, the same people` })),
          { value: APART, label: 'No, keep them apart' },
        ]}
        onChange={onChange}
      />
    );
  const question = `Do its users also visit ${nameOfSite(only)}?`;
  return (
    <>
      <Label>{question}</Label>
      <Options
        two
        label={question}
        value={value}
        options={[
          {
            value: only.slug,
            title: 'Yes, the same people',
            line: 'A visit and a signup become one journey.',
          },
          { value: APART, title: 'No, keep them apart', line: 'Two separate sets of people.' },
        ]}
        onChange={onChange}
      />
      <p className="ps-hint">{hint}</p>
    </>
  );
}

/** The same answer, once it is given. */
function SharedPeople({ app, sites }: { app: SetupProperty; sites: readonly SetupProperty[] }) {
  const site = sites.find((s) => s.namespace === app.namespace);
  return site === undefined ? null : (
    <p className="ps-hint">Its users and the visitors of {nameOfSite(site)} are the same people.</p>
  );
}

const SOURCES: readonly CardChoice<Source>[] = [
  {
    value: 'browser',
    title: 'The browser',
    line: 'Page views and clicks you name.',
    icon: <IconBox name="globe" />,
  },
  {
    value: 'server',
    title: 'Your server',
    line: 'Signups, payments and other facts.',
    icon: <IconBox name="server" />,
  },
  {
    value: 'both',
    title: 'Both',
    line: 'The most complete picture.',
    note: 'Recommended',
    icon: <IconBox name="full" />,
  },
];
