import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import type { ModuleSetupProps } from '@/shell/sdk';
import {
  AnalyticsGate,
  CardChoices,
  ConnectPanel,
  Field,
  IconBox,
  Line,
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
  useAnalyticsAddress,
  useSetupProperty,
  type CardChoice,
  type SetupPropertyState,
  type SetupStep,
} from '@/shell/sdk/setup';
import { zoneNames } from '../admin/editors';
import { ADMIN_HREF } from '../permissions';
import { FirstVisit, useFirstVisit } from './FirstVisit';
import { ASK_ALL, BY_REGION, answerOf, type RulesAnswer } from './rules';

/**
 * Web analytics' setup (PRD-15 section 5.5): which site, when it may be measured, how its visits
 * reach this server, and the first one. A project with a site is in use already and is not asked.
 */
export function WebSetup(props: ModuleSetupProps) {
  const { again, project, onNotNeeded, onEnd } = props;
  const site = useSetupProperty({ module: 'web', again, project, onNotNeeded });
  return site.asked ? (
    <AnalyticsGate title="Web analytics" needs={['store', 'collector']} again={again} onEnd={onEnd}>
      <Questions {...props} site={site} />
    </AnalyticsGate>
  ) : null;
}

const browserZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone;

/** Every time zone, with the one that is set although this browser does not list it. */
function zonesWith(zone: string) {
  const names = zoneNames();
  return (names.includes(zone) ? names : [zone, ...names]).map((z) => ({ value: z, label: z }));
}

function Questions({
  again,
  project,
  onEnd,
  site: { property, save, savePolicy },
}: ModuleSetupProps & { site: SetupPropertyState }) {
  const navigate = useNavigate();
  const { knowsCountry } = useAnalyticsAddress();
  const current = property === undefined ? undefined : mainHostOf(property);
  const [address, setAddress] = useState(current ?? '');
  // The address stands for the name until somebody types one.
  const [name, setName] = useState(property?.name === current ? '' : (property?.name ?? ''));
  const [timezone, setTimezone] = useState(() => property?.timezone ?? browserZone());
  const [chosen, setChosen] = useState<RulesAnswer | undefined>(
    startedSetup(project, 'web')['rules'] === 'own' ? 'own' : undefined,
  );
  const host = hostOf(address);
  const shown = current ?? host ?? '';

  const saved = property === undefined ? 'region' : answerOf(property.consent_policy);
  const wanted = chosen ?? saved;
  // Without a country the rules by country cannot work, so nobody can choose them.
  const answer = wanted === 'region' && !knowsCountry ? 'all' : wanted;
  // Own rules start with asking everybody; the settings open at the end to change them.
  const toSettings = answer === 'own' && (saved !== 'own' || chosen === 'own');
  const asks = property === undefined || asksFirst(property.consent_policy);
  const visit = useFirstVisit(property?.slug);

  const saveRules = async () => {
    // The policy does not say whose choice it is, and the settings open at the end.
    if (!again) noteStarted(project, 'web', { rules: answer });
    const policy = answer === 'region' ? BY_REGION : ASK_ALL;
    if (answer !== saved && !(answer === 'own' && saved === 'all')) await savePolicy(policy);
  };
  const finish = async () => {
    await onEnd('done');
    if (toSettings && property !== undefined)
      await navigate({
        to: '/admin/$section',
        params: { section: ADMIN_HREF.slice('/admin/'.length) },
        search: { property: property.slug },
      } as never);
  };

  const steps: SetupStep[] = [
    {
      id: 'site',
      label: 'Site',
      content: (
        <>
          <SetupHead title="Which site?">You can add more sites later.</SetupHead>
          <SetupPanel>
            <Field
              id="setup-web-address"
              label="Address"
              value={address}
              onValue={setAddress}
              placeholder="acme.example"
              hint="As visitors see it, with www if your site uses it."
              inputMode="url"
              data-first-field=""
            />
            {host === null ? null : (
              <div className="ps-two">
                <Field
                  id="setup-web-name"
                  label="Name"
                  value={name}
                  onValue={setName}
                  placeholder={host}
                  maxLength={200}
                />
                <SetupSelect
                  id="setup-web-zone"
                  label="Time zone of the reports"
                  value={timezone}
                  options={zonesWith(timezone)}
                  onChange={setTimezone}
                />
              </div>
            )}
          </SetupPanel>
        </>
      ),
      waiting: host === null,
      onNext: async () => {
        if (host === null) return;
        await save({ kind: 'web', host, name: name.trim() === '' ? host : name.trim(), timezone });
        setAddress(host);
      },
      describe: propertyProblem,
    },
    {
      id: 'rules',
      label: 'Rules',
      content: (
        <>
          <SetupHead title="When may we measure?">
            Applies before a visitor has answered your cookie banner.
          </SetupHead>
          <CardChoices
            label="When visits are measured"
            value={answer}
            options={RULES.map((o) =>
              o.value === 'region' && !knowsCountry ? { ...o, disabled: true } : o,
            )}
            onChange={setChosen}
          />
          <Line tone="faint">
            {knowsCountry
              ? 'This is a starting point, not legal advice.'
              : 'This server cannot tell which country a visitor is in, so rules by country are not available.'}
          </Line>
        </>
      ),
      onNext: saveRules,
      describe: propertyProblem,
    },
    {
      id: 'connect',
      label: 'Connect',
      content: (
        <>
          <SetupHead title="Connect your site">
            Two small changes. Visits then reach Wrapt through your own address.
          </SetupHead>
          <ConnectPanel what="site" host={shown} browserKey={property?.browser_keys[0]?.key} />
        </>
      ),
    },
    {
      id: 'visit',
      label: 'First visit',
      next: toSettings
        ? 'Set my own rules'
        : visit.arrived
          ? 'Open Web analytics'
          : 'I’ll do it later',
      content: <FirstVisit state={visit} host={shown} asks={asks} again={again} />,
    },
  ];
  return (
    <SetupFrame
      title="Web analytics"
      steps={steps}
      again={again}
      onEnd={(outcome) => (outcome === 'done' ? finish() : onEnd(outcome))}
    />
  );
}

const RULES: readonly CardChoice<RulesAnswer>[] = [
  {
    value: 'region',
    title: 'Ask first where it is required',
    line: 'Europe, the UK and Switzerland wait for a yes; France counts without cookies until then. Elsewhere at once.',
    note: 'Recommended',
    icon: <IconBox name="globe" />,
  },
  {
    value: 'all',
    title: 'Ask everybody first',
    line: 'Nothing is measured before a visitor agrees.',
    icon: <IconBox name="review" />,
  },
  {
    value: 'own',
    title: 'My own rules',
    line: 'Set them by country in the settings.',
    icon: <IconBox name="gear" />,
  },
];
