import { useState, type SubmitEvent } from 'react';
import { Head, IconBox, Info, Label, Pill, Problem } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { readInvites, type PeopleFact } from '../people';
import { INVITES_WAIT } from '../words';
import type { ScreenNav } from './types';

export interface PeopleScreenProps extends ScreenNav {
  facts: readonly PeopleFact[];
  /** The field as the person typed it. */
  text: string;
  onText: (text: string) => void;
  /** Who already has an invite that works (a setup that was interrupted). */
  invited?: readonly string[];
  /** The company pays and has no account yet, so the server would refuse every invite. */
  waits: boolean;
  /** Goes on without inviting anybody. */
  onSkip: () => void;
}

/** "Sign-in and people": what the server has, and whom to invite. No switches (plan D8). */
export function PeopleScreen({
  facts,
  text,
  onText,
  invited = [],
  waits,
  onSkip,
  onBack,
  onNext,
  dots,
}: PeopleScreenProps) {
  const [tried, setTried] = useState(false);
  const { emails, problem } = readInvites(text);
  const shown = tried && !waits ? problem : null;
  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    setTried(true);
    if (waits || problem === null) onNext();
  };
  const count = emails.length;
  return (
    <>
      <Head title="Sign-in and people">Invites go out once Wrapt is ready.</Head>
      <form noValidate className="contents" onSubmit={submit}>
        <div className="ob3-panel ob3-split">
          <div className="ob3-grp">
            <Label>
              Sign-in{' '}
              <Info label="About sign-in">
                Change any of this after setup, in Admin › Sign-in. Password stays on at first so
                you cannot lock yourself out. Google needs the address your team will use. A team
                starts with invite only; Company domain and Approval need email.
              </Info>
            </Label>
            <div className="ob3-list">
              {facts.map((fact) => (
                <div key={fact.id} className="ob3-lrow">
                  <IconBox name={fact.icon} />
                  <span className="ob3-lt">
                    <b>{fact.title}</b>
                    <span>{fact.line}</span>
                  </span>
                  {fact.on ? (
                    <Pill tone="good">{fact.pill}</Pill>
                  ) : fact.id === 'join' ? (
                    <Pill tone="rec">{fact.pill}</Pill>
                  ) : (
                    <Pill>{fact.pill}</Pill>
                  )}
                </div>
              ))}
            </div>
          </div>
          <div className="ob3-grp">
            <Label>
              Invite people <span className="faint">Optional</span>
            </Label>
            {waits ? (
              <p className="ob3-nowd">{INVITES_WAIT}</p>
            ) : (
              <div className="ob3-field">
                <textarea
                  id="setup-invites"
                  className="textarea"
                  rows={5}
                  aria-label="Emails, one per line"
                  aria-describedby={shown === null ? 'setup-invites-hint' : 'setup-invites-error'}
                  {...(shown === null ? {} : { 'aria-invalid': true })}
                  placeholder="One email per line"
                  autoComplete="off"
                  spellCheck={false}
                  value={text}
                  onChange={(event) => {
                    onText(event.target.value);
                  }}
                />
                {shown === null ? (
                  <span id="setup-invites-hint" className="ob3-hint">
                    {count === 0 ? '' : `${String(count)} ${count === 1 ? 'person' : 'people'}. `}
                    You get a link for each to send.
                  </span>
                ) : (
                  <Problem id="setup-invites-error">{shown}</Problem>
                )}
              </div>
            )}
            {invited.length === 0 ? null : (
              <p className="ob3-nowd">Already invited: {invited.join(', ')}</p>
            )}
          </div>
        </div>
        <Nav onBack={onBack} skip={waits || count === 0 ? null : { onSkip }} dots={dots} />
      </form>
    </>
  );
}
