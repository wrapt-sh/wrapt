import type { ReactNode } from 'react';
import type { GlyphName } from '../../look/art';
import { Head, IconBox, Label, Soft } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { pluginCountText } from '../catalog';
import type { CredentialAccount, ScreenId, SetupPlan } from '../plan';
import { invitesWait, setupSteps } from '../steps';
import { accountsText, PAYER_NAME, USE_NAME } from '../words';
import type { ScreenNav } from './types';

export interface ReviewScreenProps extends ScreenNav {
  plan: SetupPlan;
  /** The accounts setup will connect, then those that already work. */
  accounts: readonly CredentialAccount[];
  connected?: readonly CredentialAccount[];
  companyAccount?: boolean;
  /** "this server · wrapt.northwind.example". */
  runsOn: ReactNode;
  /** The screens of this path: only those have "Change". */
  flow: readonly ScreenId[];
  onGo: (screen: ScreenId) => void;
}

interface RowProps {
  icon: GlyphName;
  label: string;
  children: ReactNode;
  onChange?: (() => void) | undefined;
}

const Row = ({ icon, label, children, onChange }: RowProps) => (
  <li>
    <IconBox name={icon} />
    <span className="k">{label}</span>
    <span className="v">{children}</span>
    {onChange === undefined ? (
      <span />
    ) : (
      <Soft aria-label={`Change: ${label}`} onClick={onChange}>
        Change
      </Soft>
    )}
  </li>
);

/** The answers, and the steps "Set up Wrapt" will run: the same list as the apply's. */
export function ReviewScreen({
  plan,
  accounts,
  connected = [],
  companyAccount = false,
  runsOn,
  flow,
  onGo,
  onBack,
  onNext,
  dots,
}: ReviewScreenProps) {
  const change = (screen: ScreenId) =>
    flow.includes(screen)
      ? () => {
          onGo(screen);
        }
      : undefined;
  const team = plan.use === 'team';
  const all = [...accounts, ...connected.filter((account) => !accounts.includes(account))];
  const ai = [
    all.length === 0 ? 'None yet' : accountsText(all),
    ...(team && plan.payer !== null ? [PAYER_NAME[plan.payer]] : []),
  ];
  const invites = invitesWait(plan, accounts, companyAccount) ? 0 : plan.invites.length;
  return (
    <>
      <Head dense title="Ready to set up">
        Nothing is set up yet. Check your answers.
      </Head>
      <div className="ob3-panel">
        <ul className="ob3-sum">
          <Row icon="compass" label="How you use it" onChange={change('use')}>
            {plan.use === null ? '' : USE_NAME[plan.use]}
          </Row>
          <Row icon={team ? 'server' : 'mini'} label="Wrapt runs on">
            {runsOn}
          </Row>
          <Row icon="agents" label="Agents work">
            On computers you add after setup
          </Row>
          {flow.includes('plugins') ? (
            <Row icon="puzzle" label="Includes" onChange={change('plugins')}>
              {pluginCountText(plan.plugins) || 'No plugins yet'}
            </Row>
          ) : null}
          <Row icon="link" label="AI accounts" onChange={change('ai')}>
            {ai.join(' · ')}
          </Row>
          {plan.account === null ? null : (
            <Row icon="person" label="Account" onChange={change('account')}>
              {[plan.account.name, plan.account.email, ...(team ? [plan.account.team] : [])].join(
                ' · ',
              )}
            </Row>
          )}
          {team ? (
            <Row icon="team" label="People" onChange={change('people')}>
              {invites === 0
                ? 'No invites yet'
                : `${String(invites)} ${invites === 1 ? 'invite' : 'invites'}, sent when Wrapt is ready`}
            </Row>
          ) : null}
        </ul>
        <div className="ob3-sep" />
        <Label>What happens next</Label>
        <ol className="ob3-plan">
          {setupSteps(plan, accounts, companyAccount).map((step) => (
            <li key={step.id}>
              <span>{step.title}</span>
            </li>
          ))}
        </ol>
      </div>
      <Nav onBack={onBack} onNext={onNext} next="Set up Wrapt" dots={dots} />
    </>
  );
}
