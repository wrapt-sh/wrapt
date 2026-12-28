import { useState } from 'react';
import { Label, Line } from '../setup/look/parts';
import { useAnalyticsAddress } from './AnalyticsGate';
import { AskAgent } from './AskAgent';
import {
  SITE_HOSTS,
  connectTask,
  forwardingNotes,
  forwardingRule,
  trackerTag,
  type Connected,
  type SiteHost,
} from './forwarding';
import { SetupCode, SetupPanel, SetupSelect } from './parts';

export interface ConnectPanelProps {
  /** What is being connected: a site, or an app. */
  what: Connected;
  /** Its own address. */
  host: string;
  /** Its public browser key; absent while it is being read. */
  browserKey: string | undefined;
}

/**
 * The two changes that connect a site or an app (mockup `psConnect`): its host forwards one path
 * to this server, and every page gets the tag. Shared by Web and Product analytics.
 */
export function ConnectPanel({ what, host, browserKey = '' }: ConnectPanelProps) {
  const { address, isPublic } = useAnalyticsAddress();
  const [runsOn, setRunsOn] = useState<SiteHost>('cloudflare');
  const forward = { site: host, to: address };
  return (
    <>
      <SetupPanel>
        <Label>1. Forward one path to Wrapt</Label>
        <SetupSelect
          id="setup-site-host"
          label={`Where does the ${what} run?`}
          value={runsOn}
          options={SITE_HOSTS}
          onChange={(value) => {
            setRunsOn(value as SiteHost);
          }}
        />
        <SetupCode label="Forwarding rule" text={forwardingRule(runsOn, forward)} />
        <ul className="ps-hints">
          {forwardingNotes(runsOn, forward).map((note) => (
            <li key={note}>{note}</li>
          ))}
        </ul>
        <Label>2. Add this to every page, before the closing head tag</Label>
        <SetupCode label="Tracker code" text={trackerTag(browserKey, what)} />
        <AskAgent
          question={`Is the ${what} in one of your repositories?`}
          task={connectTask({ what, host: runsOn, key: browserKey, ...forward })}
        />
      </SetupPanel>
      {isPublic ? null : (
        <Line tone="faint">
          This server has no public address, so only visits from this computer or your network can
          arrive.
        </Line>
      )}
    </>
  );
}
