import { useState } from 'react';
import {
  CONSENT_CALL,
  Command,
  Label,
  Problem,
  SetupCode,
  SetupHead,
  SetupPanel,
  SetupRow,
  SetupState,
  Soft,
  propertyProblem,
  sinceText,
  useAnalyticsAddress,
  type SetupProperty,
} from '@/shell/sdk/setup';
import { useLiveFeed } from '../live-feed';
import { waitsLine, type Policy } from './consent';

export interface FirstEventState {
  /** The newest event, a named one before a page view; undefined while none is there. */
  name: string | undefined;
  /** How long ago it was. */
  since: string;
  /** Events could not be read. */
  failed: boolean;
}

/** The events of a new app. A page view counts too, but what the person named is worth more. */
export function useFirstEvent(app: SetupProperty | undefined): FirstEventState {
  const feed = useLiveFeed({
    namespace: app?.namespace,
    filters: [{ field: 'property', op: 'eq', value: app?.slug ?? '' }],
    poll: true,
    enabled: app !== undefined,
  });
  const newest =
    feed.events.find((e) => !e.event.startsWith('$')) ??
    feed.events.find((e) => e.event === '$pageview');
  return {
    name: newest?.event === '$pageview' ? 'Page view' : newest?.event,
    since: newest === undefined ? '' : sinceText(newest.timestamp, feed.updatedAt),
    failed: feed.isError,
  };
}

export interface FirstEventProps {
  state: FirstEventState;
  browser: boolean;
  server: boolean;
  /** The rules of the app, when events of the browser wait for a yes at least somewhere. */
  asks: Policy | undefined;
  /** The server key that was just made; undefined when it was shown before. */
  secret: string | undefined;
  onMakeKey: () => Promise<void>;
}

/** What to call in the browser and on the server, and the wait for the first event. */
export function FirstEvent({ state, browser, server, asks, secret, onMakeKey }: FirstEventProps) {
  const { knowsCountry } = useAnalyticsAddress();
  return (
    <>
      <SetupHead title="Send the first event">
        Name what people do, then use your app once.
      </SetupHead>
      <SetupPanel>
        {browser ? (
          <>
            <Label>In the browser</Label>
            <SetupCode label="Browser code" text="hx.track('report_created');" />
          </>
        ) : null}
        {browser && asks !== undefined ? (
          <>
            <Label>When somebody agrees in your cookie banner</Label>
            <SetupCode label="Consent call" text={CONSENT_CALL} />
            <p className="ps-hint">
              {knowsCountry
                ? waitsLine(asks)
                : 'This server cannot tell which country somebody is in, so the browser sends nothing before this call.'}
            </p>
          </>
        ) : null}
        {server ? <ServerKey secret={secret} onMake={onMakeKey} /> : null}
      </SetupPanel>
      <SetupPanel gap>
        {state.name === undefined ? (
          <SetupState done={false} title="Waiting for the first event">
            {state.failed
              ? 'Wrapt cannot read the events right now.'
              : 'It shows here within a few seconds.'}
          </SetupState>
        ) : (
          <SetupState done title="First event received">
            {`${state.name} · ${state.since}`}
          </SetupState>
        )}
      </SetupPanel>
    </>
  );
}

/** The key for a server. It is stored as a hash, so a page that was loaded again makes another. */
function ServerKey({
  secret,
  onMake,
}: {
  secret: string | undefined;
  onMake: () => Promise<void>;
}) {
  const { address } = useAnalyticsAddress();
  const [making, setMaking] = useState(false);
  const [problem, setProblem] = useState<string>();
  const make = async () => {
    setMaking(true);
    setProblem(undefined);
    try {
      await onMake();
    } catch (error) {
      setProblem(propertyProblem(error) ?? 'The key was not made. Try again.');
    } finally {
      setMaking(false);
    }
  };
  return (
    <>
      <Label>Server key</Label>
      {secret === undefined ? (
        <SetupRow>
          <span>A key is shown only once. Need one for your server?</span>
          <Soft disabled={making} onClick={() => void make()}>
            Make a server key
          </Soft>
        </SetupRow>
      ) : (
        <>
          <Command text={secret} name="Copy the server key" />
          <p className="ps-hint">Shown once. Works with any Segment library; send to {address}.</p>
        </>
      )}
      {problem === undefined ? null : <Problem>{problem}</Problem>}
    </>
  );
}
